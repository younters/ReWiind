//! Shares endings: rare code that ends like other rare code jumps into that instead of having
//! its own copy. Works on finished words, after registers are assigned.

use super::emit::{Fix, Leave, Piece, Target};
use super::inst::Test;
use crate::ir::{B, Map};

/// A place in the code: a piece, and words from its start.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Spot {
    pub piece: u32,
    pub at: u32,
}

/// How a piece leaves, in places.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Go {
    Done,
    Jump(Spot),
    If(Test, u32, Spot, Spot),
    Table(u32, u32),
}

pub struct Pieces<'a> {
    words: &'a [u32],
    /// The fix of each word that has one.
    fixes: Map<u32, Fix>,
    pub pieces: Vec<Piece>,
    /// What a piece's own ending became.
    into: Vec<Option<Spot>>,
    position: &'a [usize],
}

fn mix(hash: u64, n: u64) -> u64 {
    let x = (hash ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^ x >> 29
}

/// Whether two words do the same, whatever their calls save.
fn alike(a: (u32, Option<Fix>), b: (u32, Option<Fix>)) -> bool {
    let call = |fix| match fix {
        Some(Fix::Reloc(_, Target::Thunk(sym, result, _, given))) => Some((sym, result, given)),
        _ => None,
    };
    a.0 == b.0 && (a.1 == b.1 || call(a.1).is_some_and(|a| call(b.1) == Some(a)))
}

impl<'a> Pieces<'a> {
    pub fn new(
        words: &'a [u32],
        fixes: &[(u32, Fix)],
        pieces: Vec<Piece>,
        position: &'a [usize],
    ) -> Self {
        Pieces {
            words,
            fixes: fixes.iter().copied().collect(),
            into: vec![None; pieces.len()],
            pieces,
            position,
        }
    }

    fn len(&self, n: usize) -> u32 {
        (self.pieces[n].end - self.pieces[n].start) as u32
    }

    /// Where a spot at or past its piece's end is, if the piece only goes on from there.
    fn step(&self, spot: Spot) -> Option<Spot> {
        let n = spot.piece as usize;
        // Jumps are no words of their own, so what is past the end is past the jump.
        let past = spot.at.checked_sub(self.len(n))?;
        let mut to = match (self.into[n], self.pieces[n].leave) {
            (Some(to), _) => to,
            (None, Leave::Jump(to)) => self.start(to),
            _ => return None,
        };
        to.at += past;
        Some(to)
    }

    /// Where running on from `spot` first does something. Of a loop that does nothing, always
    /// the same place, whichever way in.
    fn resolve(&self, mut spot: Spot) -> Spot {
        for _ in 0..=self.pieces.len() {
            match self.step(spot) {
                Some(to) => spot = to,
                None => return spot,
            }
        }
        let mut least = spot;
        let first = spot;
        while let Some(to) = self.step(spot) {
            spot = to;
            if (to.piece, to.at) < (least.piece, least.at) {
                least = to;
            }
            if to == first {
                break;
            }
        }
        least
    }

    /// Makes branches that go to one place either way jumps, so ways lead through them.
    fn settle(&mut self) {
        loop {
            let mut changed = false;
            for n in 0..self.pieces.len() {
                if let Leave::If(_, _, yes, no) = self.pieces[n].leave
                    && self.block(yes) == self.block(no)
                {
                    self.pieces[n].leave = Leave::Jump(yes);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn start(&self, b: B) -> Spot {
        Spot {
            piece: self.position[b as usize] as u32,
            at: 0,
        }
    }

    /// Where block `b` begins.
    pub fn block(&self, b: B) -> Spot {
        self.resolve(self.start(b))
    }

    pub fn leave(&self, n: usize) -> Go {
        if let Some(to) = self.into[n] {
            return Go::Jump(self.resolve(to));
        }
        match self.pieces[n].leave {
            Leave::Done => Go::Done,
            Leave::Jump(to) => Go::Jump(self.block(to)),
            Leave::If(test, r, yes, no) => {
                let (yes, no) = (self.block(yes), self.block(no));
                if yes == no {
                    Go::Jump(yes)
                } else {
                    Go::If(test, r, yes, no)
                }
            }
            Leave::Table(table, r) => Go::Table(table, r),
        }
    }

    /// Whether a piece does nothing but go on elsewhere: nothing leads to it, for `resolve`
    /// leads on.
    pub fn empty(&self, n: usize) -> bool {
        let here = Spot {
            piece: n as u32,
            at: 0,
        };
        self.len(n) == 0
            && (self.resolve(here) != here || matches!(self.pieces[n].leave, Leave::Done))
    }

    /// The fix of the word at `at`, after sharing.
    pub fn fix(&self, at: u32) -> Option<Fix> {
        self.fixes.get(&at).copied()
    }

    fn word(&self, spot: Spot) -> (u32, Option<Fix>) {
        let at = self.pieces[spot.piece as usize].start as u32 + spot.at;
        (self.words[at as usize], self.fixes.get(&at).copied())
    }

    /// Whether the code from both places does the same, and that from `b` does without `a`'s.
    fn same(&self, mut a: Spot, mut b: Spot) -> bool {
        let first = a;
        for _ in 0..4096 {
            (a, b) = (self.resolve(a), self.resolve(b));
            if a == b {
                return a.piece != first.piece || a.at < first.at;
            }
            if b.piece == first.piece && b.at >= first.at {
                return false;
            }
            let ends = |s: Spot| s.at >= self.len(s.piece as usize);
            match (ends(a), ends(b)) {
                (true, true) => {
                    let (a, b) = (self.leave(a.piece as usize), self.leave(b.piece as usize));
                    return a == b && !matches!(a, Go::Table(..));
                }
                (false, false) if alike(self.word(a), self.word(b)) => {}
                _ => return false,
            }
            a.at += 1;
            b.at += 1;
        }
        false
    }

    /// Makes the code from `b`, which is the `same` as that from `a`, save what `a`'s calls do.
    fn widen(&mut self, mut a: Spot, mut b: Spot) {
        loop {
            (a, b) = (self.resolve(a), self.resolve(b));
            let ends = |s: Spot| s.at >= self.len(s.piece as usize);
            if a == b || ends(a) {
                return;
            }
            let at = |s: Spot| self.pieces[s.piece as usize].start as u32 + s.at;
            let (from, to) = (at(a), at(b));
            if let Some(&Fix::Reloc(_, Target::Thunk(_, _, more, _))) = self.fixes.get(&from)
                && let Some(Fix::Reloc(_, Target::Thunk(_, _, keep, _))) = self.fixes.get_mut(&to)
            {
                *keep = keep.with(more);
            }
            a.at += 1;
            b.at += 1;
        }
    }

    /// Sends the endings of pieces that `rare` allows to others that do the same.
    pub fn share(&mut self, rare: impl Fn(usize) -> bool) {
        self.settle();
        let list: Vec<usize> = (0..self.pieces.len()).filter(|&n| rare(n)).collect();
        if list.len() < 2 {
            return;
        }
        // Blocks that became the same make their predecessors' endings the same.
        for _ in 0..4 {
            let mut changed = false;
            let mut known: Map<u64, Spot> = Map::default();
            for &n in &list {
                let place = |s: Spot| u64::from(s.piece) << 32 | u64::from(s.at);
                let (mut hash, least) = match self.leave(n) {
                    // The jump into the other's code replaces the last word.
                    Go::Done => (1, 2),
                    // A jump there may already be: at the end of the line it takes no room.
                    Go::Jump(to) => (mix(2, place(to)), 1 + u32::from(to.piece as usize == n + 1)),
                    Go::If(test, r, yes, no) => {
                        let test = match test {
                            Test::Cond(c) => c as u64,
                            Test::NonZero(w) => 32 + u64::from(w),
                            Test::Zero(w) => 34 + u64::from(w),
                            Test::BitSet(n) => 64 + u64::from(n),
                            Test::BitClear(n) => 128 + u64::from(n),
                        };
                        let head = mix(mix(3, test), r.into());
                        (mix(mix(head, place(yes)), place(no)), 1)
                    }
                    Go::Table(..) => continue,
                };
                let before = self.len(n);
                let mut hashes = Vec::with_capacity(before as usize);
                let mut best = None;
                for at in (0..before).rev() {
                    let spot = Spot {
                        piece: n as u32,
                        at,
                    };
                    let (word, fix) = self.word(spot);
                    hash = mix(hash, word.into());
                    if fix.is_some() {
                        hash = mix(hash, 7);
                    }
                    hashes.push(hash);
                    if let Some(&other) = known.get(&hash)
                        && other.piece as usize != n
                        && self.same(spot, other)
                    {
                        best = Some((at, other));
                    }
                }
                if let Some((at, other)) = best
                    && before - at >= least
                {
                    let piece = n as u32;
                    self.widen(Spot { piece, at }, other);
                    self.pieces[n].end = self.pieces[n].start + at as usize;
                    self.into[n] = Some(other);
                    changed = true;
                }
                for (at, hash) in (0..before).rev().zip(hashes) {
                    if at < self.len(n) {
                        let piece = n as u32;
                        known.entry(hash).or_insert(Spot { piece, at });
                    }
                }
            }
            if !changed {
                break;
            }
            self.settle();
        }
    }
}
