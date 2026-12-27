//! What register allocation added, to compare allocators without running anything.

use super::inst::{Allocated, Edit, Kind, Machine};
use std::ops::AddAssign;

/// Each as a number of instructions, and weighted by how often their blocks run, in
/// thousandths of a run of the function.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Counts {
    /// Copies from register to register, the code's own included if they are still there.
    pub moves: (u64, u64),
    pub loads: (u64, u64),
    pub stores: (u64, u64),
    /// Constants made again on the way into a block.
    pub constants: (u64, u64),
    /// Registers saved and given back for the caller.
    pub saved: u64,
    /// Every instruction.
    pub all: (u64, u64),
}

impl AddAssign for Counts {
    fn add_assign(&mut self, other: Self) {
        let add = |a: &mut (u64, u64), b: (u64, u64)| *a = (a.0 + b.0, a.1 + b.1);
        add(&mut self.moves, other.moves);
        add(&mut self.loads, other.loads);
        add(&mut self.stores, other.stores);
        add(&mut self.constants, other.constants);
        add(&mut self.all, other.all);
        self.saved += other.saved;
    }
}

impl std::fmt::Display for Counts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (what, n) in [
            ("all", self.all),
            ("moves", self.moves),
            ("loads", self.loads),
            ("stores", self.stores),
            ("constants", self.constants),
        ] {
            write!(f, "{what} {} (weighted {}), ", n.0, n.1 / 1000)?;
        }
        write!(f, "saved registers {}", self.saved)
    }
}

pub(super) fn count(m: &Machine, out: &Allocated, saved: usize) -> Counts {
    let mut counts = Counts {
        saved: saved as u64,
        ..Counts::default()
    };
    let add = |to: &mut (u64, u64), weight: u64| *to = (to.0 + 1, to.1 + weight);
    let mut edits = out.edits.iter().peekable();
    // The edits are in the order of the instructions, and so are the blocks'.
    let mut blocks: Vec<_> = m.blocks.iter().collect();
    blocks.sort_unstable_by_key(|b| b.start);
    for block in blocks {
        // One loop must not hide the rest.
        let weight = (block.freq.min(8.0) * 1000.0) as u64;
        while let Some((_, edit)) = edits.next_if(|e| e.0.inst().index() < block.end as usize) {
            let to = match edit {
                Edit::Move { from, .. } if from.is_stack() => &mut counts.loads,
                Edit::Move { to, .. } if to.is_stack() => &mut counts.stores,
                Edit::Move { .. } => &mut counts.moves,
                Edit::Set { .. } => &mut counts.constants,
            };
            add(to, weight);
            add(&mut counts.all, weight);
        }
        let range = block.start as usize..block.end as usize;
        for (i, inst) in range.clone().zip(&m.insts[range]) {
            let words = match inst.kind {
                Kind::None => 0,
                Kind::Int(value) => {
                    let mut words = Vec::new();
                    super::emit::integer(&mut words, 0, value);
                    words.len()
                }
                _ => 1,
            };
            for _ in 0..words {
                add(&mut counts.all, weight);
            }
            let at = out.of(i);
            if inst.may_copy() && at.len() > 1 && at[1..].iter().all(|a| *a != at[0]) {
                add(&mut counts.moves, weight);
            }
        }
    }
    counts
}
