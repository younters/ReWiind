//! Our register allocator.
//!
//! One walk over the blocks in reverse postorder keeps a table of what each register holds.
//! When registers run out, the value read again furthest ahead leaves; a way that is rarely
//! taken counts as far. A block starts with what its most frequent predecessor ended with, and
//! the other ways in are made to match, so moves and reloads fall on rare edges. A value that
//! ever leaves its register is stored once, at the cheapest places that cover all its reloads.
//!
//! `check` verifies the result.

use super::inst::{Allocated, Edit, Keep, Kind, Machine};
use regalloc2::{
    Allocation, Function, Inst, Operand, OperandConstraint, OperandKind, PReg, PRegSet, ProgPoint,
    RegClass, SpillSlot,
};
use std::collections::BTreeMap as Map;

pub type Keeps = std::collections::HashMap<u32, Keep>;

const NONE: u32 = u32::MAX;
const NOWHERE: u8 = 255;
/// The distance to something that is not there.
const NEVER: u32 = u32::MAX;
/// The value whose slot is for breaking cycles of moves.
const TEMP: u32 = u32::MAX - 1;
/// What a rare way adds to the distance of what is read on it.
const FAR: u32 = 1 << 20;

/// Registers of both classes as bits: integers from 0, floats from 32.
fn bit(r: PReg) -> u8 {
    r.hw_enc() as u8 + if r.class() == RegClass::Int { 0 } else { 32 }
}
fn preg(n: u8) -> PReg {
    if n < 32 {
        PReg::new(n as usize, RegClass::Int)
    } else {
        PReg::new(n as usize - 32, RegClass::Float)
    }
}
fn bits(set: PRegSet) -> u64 {
    set.into_iter().fold(0, |all, r| all | 1 << bit(r))
}
const INTS: u64 = 0xffff_ffff;

/// Registers that calls leave alone, and those that cost the function a save.
const SAVED: u64 = 0x1ff8_0000;
const COSTLY: u64 = SAVED | 0xff00 << 32;
const SCRATCH: [u8; 2] = [17, 32 + 31];

fn usable(pinned: usize) -> u64 {
    let ints = 0xffff | (0x1ff8_0000 & ((1 << (29 - pinned)) - 1));
    ints | 0x7fff_ffff << 32
}

/// Moves from one place to another.
type Moves = Vec<(Place, Place)>;

struct Allocator<'m> {
    m: &'m Machine,
    usable: u64,
    /// Where most registers have to be saved, those that do not.
    cheap: u64,
    classes: Vec<RegClass>,
    order: Vec<usize>,
    /// Position in `order`, or `NONE` for a block nothing reaches.
    place: Vec<u32>,
    idom: Vec<usize>,
    depth: Vec<u32>,
    /// What lives on entry to each block and how far ahead it is read.
    live: Vec<Vec<(u32, u32)>>,
    /// Whether a value lives across an ordinary call that is not rare.
    crosses: Vec<bool>,
    /// The register a value would like: of a fixed reader.
    wish: Vec<u8>,
    /// Values joined by parameters or copies, and the register their group last had.
    group: Vec<u32>,
    group_at: Vec<u8>,
    /// The register a value goes to in the end, as the last walk had it, and how often.
    target: Vec<(u8, f32)>,
    /// Registers in use at the start of the loop around.
    kept: u64,
    /// The distance from each operand to the next reader of its value, and from the start of
    /// the block to that of each parameter.
    then: Vec<u32>,
    first_read: Vec<u32>,
    /// The block each value is a parameter of, or `NONE`.
    param_of: Vec<u32>,
    // The state of the walk.
    holds: [u32; 64],
    /// Which of them hold something.
    used: u64,
    at: Vec<u8>,
    next: Vec<u32>,
    // Results.
    starts: Vec<Vec<(u32, u8)>>,
    ends: Vec<Vec<(u32, u8)>>,
    /// Where each value is defined: block, point, register.
    defined: Vec<(u32, ProgPoint, u8)>,
    /// Parameters that begin in their slot, whether also in a register or not.
    slotted: Vec<bool>,
    /// Blocks that read a value's slot.
    reads: Map<u32, Vec<u32>>,
    allocs: Vec<Allocation>,
    /// Operands and edits that name a value's slot, once it has one.
    slot_operands: Vec<(usize, u32)>,
    edits: Vec<(ProgPoint, u8, Place, Place)>,
    /// Moves done at once on the ways between blocks, and the blocks those lead to.
    ways: Vec<((ProgPoint, u8), usize, Moves)>,
    /// What cold calls must keep.
    keeps: Keeps,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
enum Place {
    Reg(u8),
    /// The slot of this value.
    Slot(u32),
    /// A constant, made on the way.
    Int(u64),
}

/// Order of the edits at one point: what the way in brings, stores, the rest.
const WAY: u8 = 0;
const STORE: u8 = 1;
const LOCAL: u8 = 2;
/// At a block's last instruction: what the way out needs.
const LEAVE: u8 = 3;

/// Also returns what each cold call must leave alone.
pub fn run(m: &Machine, pinned: usize) -> Result<(Allocated, Keeps), String> {
    let mut a = Allocator::new(m, pinned);
    a.liveness();
    a.wishes();
    a.distances();
    // The first walks only learn which register each parameter gets: in the next, the values
    // that go there on some way aim for it. That moves parameters too, so twice.
    for _ in 0..2 {
        a.walk()?;
        a.learn();
    }
    a.walk()?;
    a.ways(false);
    a.stores();
    a.ways(true);
    let keeps = std::mem::take(&mut a.keeps);
    Ok((a.finish(), keeps))
}

impl<'m> Allocator<'m> {
    fn new(m: &'m Machine, pinned: usize) -> Self {
        let n = m.blocks.len();
        let mut seen = vec![false; n];
        let mut order = Vec::with_capacity(n);
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some((b, i)) = stack.last_mut() {
            if let Some(s) = m.blocks[*b].succs.get(*i) {
                *i += 1;
                if !std::mem::replace(&mut seen[s.index()], true) {
                    stack.push((s.index(), 0));
                }
            } else {
                order.push(*b);
                stack.pop();
            }
        }
        order.reverse();
        let mut place = vec![NONE; n];
        for (i, &b) in order.iter().enumerate() {
            place[b] = i as u32;
        }
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &order[1..] {
                let mut best = usize::MAX;
                for p in &m.blocks[b].preds {
                    let mut p = p.index();
                    if place[p] == NONE || idom[p] == usize::MAX {
                        continue;
                    }
                    if best == usize::MAX {
                        best = p;
                        continue;
                    }
                    while p != best {
                        while place[p] > place[best] {
                            p = idom[p];
                        }
                        while place[best] > place[p] {
                            best = idom[best];
                        }
                    }
                }
                if idom[b] != best {
                    idom[b] = best;
                    changed = true;
                }
            }
        }
        let mut depth = vec![0; n];
        for &b in &order[1..] {
            depth[b] = depth[idom[b]] + 1;
        }
        let mut classes = vec![RegClass::Int; m.vregs];
        for op in &m.operands {
            if allocated(op) {
                classes[op.vreg().vreg()] = op.class();
            }
        }
        let mut param_of = vec![NONE; m.vregs];
        for (b, block) in m.blocks.iter().enumerate() {
            for v in &block.params {
                classes[v.vreg()] = v.class();
                param_of[v.vreg()] = b as u32;
            }
        }
        Allocator {
            m,
            classes,
            usable: usable(pinned),
            cheap: bits(m.free),
            order,
            place,
            idom,
            depth,
            live: vec![Vec::new(); n],
            crosses: vec![false; m.vregs],
            wish: vec![NOWHERE; m.vregs],
            group: (0..m.vregs as u32).collect(),
            group_at: vec![NOWHERE; m.vregs],
            target: vec![(NOWHERE, 0.0); m.vregs],
            kept: 0,
            then: vec![NEVER; m.operands.len()],
            first_read: vec![NEVER; m.vregs],
            param_of,
            holds: [NONE; 64],
            used: 0,
            at: vec![NOWHERE; m.vregs],
            next: vec![NEVER; m.vregs],
            starts: vec![Vec::new(); n],
            ends: vec![Vec::new(); n],
            defined: vec![(NONE, ProgPoint::before(Inst::new(0)), NOWHERE); m.vregs],
            slotted: vec![false; m.vregs],
            reads: Map::default(),
            allocs: vec![Allocation::none(); m.operands.len()],
            slot_operands: Vec::new(),
            edits: Vec::new(),
            ways: Vec::new(),
            keeps: Keeps::new(),
        }
    }

    fn operands(&self, i: usize) -> &'m [Operand] {
        self.m.inst_operands(Inst::new(i))
    }

    /// Sets `next` to the distances from the end of `b`; returns what it set.
    fn after(&mut self, b: usize) -> Vec<u32> {
        let mut set = Vec::new();
        let block = &self.m.blocks[b];
        let mut note = |next: &mut Vec<u32>, v: u32, d: u32| {
            if next[v as usize] == NEVER {
                set.push(v);
            }
            next[v as usize] = next[v as usize].min(d);
        };
        for (n, s) in block.succs.iter().enumerate() {
            let s = s.index();
            let far = if self.m.blocks[s].freq < block.freq * 0.1 {
                FAR
            } else {
                0
            };
            for &(v, d) in &self.live[s] {
                note(&mut self.next, v, d.saturating_add(far).min(NEVER - 1));
            }
            for a in &block.args[n] {
                if self.m.known.contains_key(&(a.vreg() as u32)) {
                    continue;
                }
                note(&mut self.next, a.vreg() as u32, far);
            }
        }
        set
    }

    /// Finds what lives where, and how far ahead it is read.
    fn liveness(&mut self) {
        for round in 0.. {
            let mut changed = false;
            for n in (0..self.order.len()).rev() {
                let b = self.order[n];
                let mut known = self.after(b);
                let block = &self.m.blocks[b];
                let len = block.end - block.start;
                for &v in &known {
                    let d = &mut self.next[v as usize];
                    *d = d.saturating_add(len).min(NEVER - 1);
                }
                for i in (block.start..block.end).rev() {
                    let ops = self.operands(i as usize);
                    for op in ops.iter().filter(|o| allocated(o)) {
                        let v = op.vreg().vreg();
                        if op.kind() == OperandKind::Def {
                            self.next[v] = NEVER;
                        }
                    }
                    for op in ops.iter().filter(|o| allocated(o)) {
                        let v = op.vreg().vreg();
                        if op.kind() == OperandKind::Use {
                            self.next[v] = i - block.start;
                            known.push(v as u32);
                        }
                    }
                }
                for p in &block.params {
                    self.next[p.vreg()] = NEVER;
                }
                let mut list = Vec::with_capacity(known.len());
                for v in known {
                    let d = std::mem::replace(&mut self.next[v as usize], NEVER);
                    if d != NEVER {
                        list.push((v, d));
                    }
                }
                list.sort_unstable();
                if list != self.live[b] {
                    // Later rounds only refine distances; the sets settle first.
                    changed |= round < 4 || list.len() != self.live[b].len();
                    self.live[b] = list;
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn find(&mut self, mut v: u32) -> u32 {
        while self.group[v as usize] != v {
            let up = self.group[self.group[v as usize] as usize];
            self.group[v as usize] = up;
            v = up;
        }
        v
    }
    fn join(&mut self, a: u32, b: u32) {
        let (a, b) = (self.find(a), self.find(b));
        self.group[a as usize] = b;
    }

    /// Learns which values cross calls and which registers they would like.
    fn wishes(&mut self) {
        let m = self.m;
        for n in 0..self.order.len() {
            let b = self.order[n];
            let block = &m.blocks[b];
            for (s, args) in block.succs.iter().zip(&block.args) {
                for (p, a) in m.blocks[s.index()].params.iter().zip(args) {
                    if m.known.contains_key(&(a.vreg() as u32)) {
                        continue;
                    }
                    self.join(p.vreg() as u32, a.vreg() as u32);
                }
            }
            let calls = (block.start..block.end)
                .any(|i| matches!(m.insts[i as usize].kind, Kind::Call(_) | Kind::CallReg));
            // Live now, walking backwards.
            let mut now: std::collections::HashSet<u32> = Default::default();
            if calls && block.freq >= 0.02 {
                now.extend(self.after(b));
                for &v in &now {
                    self.next[v as usize] = NEVER;
                }
            }
            for i in (block.start..block.end).rev() {
                let ops = self.operands(i as usize);
                if m.insts[i as usize].may_copy()
                    && ops.iter().all(allocated)
                    && ops[1].vreg() == ops[ops.len() - 1].vreg()
                {
                    self.join(ops[0].vreg().vreg() as u32, ops[1].vreg().vreg() as u32);
                }
                for op in ops.iter().filter(|o| allocated(o)) {
                    let v = op.vreg().vreg();
                    if let OperandConstraint::FixedReg(r) = op.constraint() {
                        self.wish[v] = bit(r);
                    }
                    if op.kind() == OperandKind::Def {
                        now.remove(&(v as u32));
                    }
                }
                if calls && block.freq >= 0.02 {
                    if matches!(m.insts[i as usize].kind, Kind::Call(_) | Kind::CallReg) {
                        for &v in &now {
                            self.crosses[v as usize] = true;
                        }
                    }
                    for op in ops.iter().filter(|o| allocated(o)) {
                        if op.kind() == OperandKind::Use {
                            now.insert(op.vreg().vreg() as u32);
                        }
                    }
                }
            }
        }
    }

    /// Finds `then` and `first_read`, which all walks use.
    fn distances(&mut self) {
        let m = self.m;
        for n in 0..self.order.len() {
            let b = self.order[n];
            let block = &m.blocks[b];
            let mut touched = self.after(b);
            let len = block.end - block.start;
            for &v in &touched {
                let d = &mut self.next[v as usize];
                *d = d.saturating_add(len).min(NEVER - 1);
            }
            for i in (block.start..block.end).rev() {
                let first = m.insts[i as usize].first as usize;
                let ops = self.operands(i as usize);
                for (n, op) in ops.iter().enumerate().filter(|(_, o)| allocated(o)) {
                    self.then[first + n] = self.next[op.vreg().vreg()];
                }
                for op in ops.iter().filter(|o| allocated(o)) {
                    let v = op.vreg().vreg();
                    touched.push(v as u32);
                    if op.kind() == OperandKind::Def {
                        self.next[v] = NEVER;
                    }
                }
                for op in ops.iter().filter(|o| allocated(o)) {
                    if op.kind() == OperandKind::Use {
                        self.next[op.vreg().vreg()] = i - block.start;
                    }
                }
            }
            for p in &block.params {
                self.first_read[p.vreg()] = self.next[p.vreg()];
            }
            for v in touched {
                self.next[v as usize] = NEVER;
            }
        }
    }

    fn walk(&mut self) -> Result<(), String> {
        for n in 0..self.order.len() {
            self.block(self.order[n])?;
        }
        Ok(())
    }

    /// Finds where values end up from where the last walk had them, and forgets the rest.
    /// What a parameter gets on some way in aims for the parameter's own target, or for the
    /// register that begins with; the one that saves the most moves over all the ways decides.
    fn learn(&mut self) {
        let m = self.m;
        self.target.fill((NOWHERE, 0.0));
        let mut sums: Vec<Vec<(u8, f32)>> = vec![Vec::new(); m.vregs];
        let mut start_of = vec![NOWHERE; m.vregs];
        for n in (0..self.order.len()).rev() {
            let b = self.order[n];
            let block = &m.blocks[b];
            for (s, args) in block.succs.iter().zip(&block.args) {
                let s = s.index();
                let back = self.place[s] <= n as u32;
                let often = block.freq.min(m.blocks[s].freq) + 1e-4;
                if args.is_empty() {
                    continue;
                }
                for &(v, r) in &self.starts[s] {
                    start_of[v as usize] = r;
                }
                for (p, a) in m.blocks[s].params.iter().zip(args) {
                    let start = start_of[p.vreg()];
                    let target = self.target[p.vreg()].0;
                    let r = if back || target == NOWHERE {
                        start
                    } else {
                        target
                    };
                    let a = a.vreg();
                    if r == NOWHERE {
                        continue;
                    }
                    let best = &mut self.target[a];
                    let sums = &mut sums[a];
                    if sums.is_empty() {
                        if best.0 == r || best.0 == NOWHERE {
                            *best = (r, best.1 + often);
                            continue;
                        }
                        sums.push(*best);
                    }
                    let sum = match sums.iter_mut().find(|e| e.0 == r) {
                        Some(e) => {
                            e.1 += often;
                            e.1
                        }
                        None => {
                            sums.push((r, often));
                            often
                        }
                    };
                    if best.0 == r || sum > best.1 {
                        *best = (r, sum);
                    }
                }
                for &(v, _) in &self.starts[s] {
                    start_of[v as usize] = NOWHERE;
                }
            }
        }
        self.kept = 0;
        self.group_at.fill(NOWHERE);
        self.at.fill(NOWHERE);
        self.holds.fill(NONE);
        self.used = 0;
        self.slotted.fill(false);
        self.reads.clear();
        self.edits.clear();
        self.slot_operands.clear();
        self.keeps.clear();
    }

    fn free(&self) -> u64 {
        self.usable & !self.used
    }
    fn put(&mut self, v: u32, r: u8) {
        self.holds[r as usize] = v;
        self.used |= 1 << r;
        self.at[v as usize] = r;
        let g = self.find(v);
        self.group_at[g as usize] = r;
    }
    /// Takes a value out of its register.
    fn drop(&mut self, v: u32) {
        let r = std::mem::replace(&mut self.at[v as usize], NOWHERE);
        if r != NOWHERE {
            self.holds[r as usize] = NONE;
            self.used &= !(1 << r);
        }
    }

    /// The best of the free registers for a value, if there are any.
    fn choose(&mut self, v: u32, free: u64) -> Option<u8> {
        if free == 0 {
            return None;
        }
        let crosses = self.crosses[v as usize] && free & INTS != 0;
        let g = self.find(v);
        let near = [
            self.wish[v as usize],
            self.target[v as usize].0,
            self.group_at[g as usize],
        ];
        for r in near {
            if r != NOWHERE && free & 1 << r != 0 && (!crosses || SAVED & 1 << r != 0) {
                return Some(r);
            }
        }
        let (first, then) = if crosses {
            (free & SAVED, free & !SAVED)
        } else {
            (free & !COSTLY, free & COSTLY)
        };
        // Those that cost no save, where the others do.
        let first = if first & self.cheap != 0 {
            first & self.cheap
        } else {
            first
        };
        // Not where a value of the loop goes back to, if there is a choice.
        let first = if first & !self.kept != 0 {
            first & !self.kept
        } else {
            first
        };
        // High caller-saved registers first: the low ones are where arguments go.
        if first == 0 {
            return Some(then.trailing_zeros() as u8);
        }
        Some(if crosses {
            first.trailing_zeros() as u8
        } else {
            63 - first.leading_zeros() as u8
        })
    }

    /// The register among `among` whose value is read last, and when.
    fn furthest(&self, among: u64) -> Option<(u8, u32)> {
        each(among & self.used)
            .map(|r| (r, self.next[self.holds[r as usize] as usize]))
            .max_by_key(|&(r, d)| (d, std::cmp::Reverse(r)))
    }

    /// A register for `v` now, outside `not`: a free one, or that of the value read last.
    fn take(&mut self, v: u32, class: RegClass, not: u64) -> Result<u8, String> {
        let mine = of(class) & self.usable & !not;
        let free = self.free() & mine;
        if let Some(r) = self.choose(v, free) {
            return Ok(r);
        }
        let (r, _) = self
            .furthest(mine)
            .ok_or("no register for an instruction's operands")?;
        self.drop(self.holds[r as usize]);
        Ok(r)
    }

    fn read_slot(&mut self, v: u32, b: usize) {
        let list = self.reads.entry(v).or_default();
        if !list.contains(&(b as u32)) {
            list.push(b as u32);
        }
    }

    /// What the registers hold when `b` starts.
    fn start(&mut self, b: usize) {
        for r in each(std::mem::take(&mut self.used)) {
            let v = std::mem::replace(&mut self.holds[r as usize], NONE);
            self.at[v as usize] = NOWHERE;
        }
        let m = self.m;
        let block = &m.blocks[b];
        // The ways in from blocks already walked, and how often each is taken.
        let mut from: Vec<(f32, usize, usize)> = Vec::new();
        let mut loops = false;
        for p in &block.preds {
            let p = p.index();
            if self.place[p] >= self.place[b] {
                loops |= self.place[p] != NONE;
                continue;
            }
            let way = m.blocks[p].succs.iter().position(|s| s.index() == b);
            // Between rare ways, the number of moves counts.
            let weight = m.blocks[p].freq.min(block.freq) + 1e-4;
            from.push((weight, p, way.unwrap_or(0)));
        }
        if from.is_empty() {
            return;
        }
        let live = std::mem::take(&mut self.live[b]);
        // In a loop that wants more registers than there are, what it does not read goes.
        let crowded = loops && self.crowded(b, live.len());
        // Each way votes for where it already has a value, or a parameter's argument.
        let mut votes: Vec<(u32, u8, f32)> = Vec::new();
        let mut inside: Vec<(u32, f32)> = Vec::new();
        let all: f32 = from.iter().map(|f| f.0).sum();
        for &(weight, p, way) in &from {
            for &(v, r) in &self.ends[p] {
                let d = self.next[v as usize];
                if d != NEVER && !(crowded && d >= FAR) {
                    votes.push((v, r, weight));
                    inside.push((v, weight));
                }
                self.at[v as usize] = r;
            }
            for (p, a) in block.params.iter().zip(&m.blocks[p].args[way]) {
                let r = self.at[a.vreg()];
                if self.next[p.vreg()] != NEVER && r != NOWHERE {
                    votes.push((p.vreg() as u32, r, weight));
                }
            }
            for &(v, _) in &self.ends[p] {
                self.at[v as usize] = NOWHERE;
            }
        }
        if loops {
            // The ways back aim for where the first walk began.
            for &(v, r) in &self.starts[b] {
                let r = match self.target[v as usize].0 {
                    NOWHERE => r,
                    target => target,
                };
                votes.push((v, r, block.freq));
            }
        }
        votes.sort_by_key(|e| (e.0, e.1));
        votes.dedup_by(|b, a| {
            let same = (a.0, a.1) == (b.0, b.1);
            a.2 += if same { b.2 } else { 0.0 };
            same
        });
        inside.sort_by_key(|e| e.0);
        inside.dedup_by(|b, a| {
            a.1 += if a.0 == b.0 { b.1 } else { 0.0 };
            a.0 == b.0
        });
        // What most ways have in some register.
        inside.retain(|e| e.1 * 2.0 > all);
        let mut wants: Vec<Want> = Vec::new();
        for (v, r, w) in votes {
            let param = self.param_of[v as usize] == b as u32;
            let suits = !self.crosses[v as usize] || r >= 32 || SAVED & 1 << r != 0;
            if !(param && suits) && inside.binary_search_by_key(&v, |e| e.0).is_err() {
                continue;
            }
            if wants.last().is_none_or(|w| w.v != v) {
                wants.push(Want {
                    v,
                    next: self.next[v as usize],
                    choices: Vec::new(),
                    got: None,
                });
            }
            if let Some(want) = wants.last_mut() {
                want.choices.push((r, weight(w)));
            }
        }
        for want in &mut wants {
            // The register it goes to later counts too: a move not needed there. The ways
            // back into a loop have spoken for it already.
            let (r, often) = self.target[want.v as usize];
            let lost = self.crosses[want.v as usize] && r < 32 && SAVED & 1 << r == 0;
            if loops || r == NOWHERE || lost {
                continue;
            }
            let more = weight(often.min(block.freq) * LATER);
            match want.choices.iter_mut().find(|c| c.0 == r) {
                Some(c) => c.1 += more,
                None => want.choices.push((r, more)),
            }
        }
        settle(&mut wants);
        for want in &wants {
            if let Some(n) = want.got {
                self.put(want.v, want.choices[n].0);
            }
        }
        // The rest: values most ways have in some register, and parameters.
        let mut waiting: Vec<(u32, u32)> = block
            .params
            .iter()
            .map(|p| p.vreg() as u32)
            .chain(inside.iter().map(|e| e.0))
            .filter(|&v| self.at[v as usize] == NOWHERE && self.next[v as usize] != NEVER)
            .map(|v| (self.next[v as usize], v))
            .collect();
        waiting.sort_unstable();
        for (d, p) in waiting {
            let mine = of(self.class(p)) & self.usable;
            let free = self.free() & mine;
            let r = self.choose(p, free).or_else(|| {
                let (r, last) = self.furthest(mine)?;
                (last > d).then_some(r)
            });
            match r {
                Some(r) => {
                    let old = self.holds[r as usize];
                    if old != NONE {
                        self.drop(old);
                        if self.param_of[old as usize] == b as u32 {
                            self.slotted[old as usize] = true;
                        }
                    }
                    self.put(p, r);
                }
                None if self.param_of[p as usize] == b as u32 => {
                    self.slotted[p as usize] = true;
                }
                None => {}
            }
        }
        // What a loop reads soon had better be in registers before it.
        if loops {
            let mut wanted: Vec<(u32, u32)> = live
                .iter()
                .filter(|&&(v, d)| d < FAR && self.at[v as usize] == NOWHERE)
                .map(|&(v, d)| (d, v))
                .collect();
            wanted.sort_unstable();
            for (_, v) in wanted {
                let mine = of(self.class(v)) & self.usable;
                let mut free = self.free() & mine;
                if self.crosses[v as usize] && self.class(v) == RegClass::Int {
                    free &= SAVED;
                }
                if free.count_ones() > 2
                    && let Some(r) = self.choose(v, free)
                {
                    self.put(v, r);
                }
            }
        }
        if loops {
            self.kept = self.used;
        }
        self.live[b] = live;
    }

    /// Whether the loop from `b` wants more registers than there are.
    fn crowded(&self, b: usize, live: usize) -> bool {
        live > 20
            || self.m.blocks[b]
                .preds
                .iter()
                .any(|p| self.live[p.index()].len() > 20)
    }

    fn class(&self, v: u32) -> RegClass {
        self.classes[v as usize]
    }

    fn block(&mut self, b: usize) -> Result<(), String> {
        let m = self.m;
        let block = &m.blocks[b];
        for n in 0..self.live[b].len() {
            let (v, d) = self.live[b][n];
            self.next[v as usize] = d;
        }
        for p in &block.params {
            self.next[p.vreg()] = self.first_read[p.vreg()];
        }
        self.start(b);
        let begin = ProgPoint::before(Inst::new(block.start as usize));
        self.starts[b] = self.state();
        for p in &block.params {
            let p = p.vreg();
            self.defined[p] = (b as u32, begin, self.at[p]);
        }
        for i in block.start..block.end {
            self.inst(b, i as usize)?;
        }
        self.ends[b] = self.state();
        for i in block.start..block.end {
            for op in self.operands(i as usize).iter().filter(|o| allocated(o)) {
                self.next[op.vreg().vreg()] = NEVER;
            }
        }
        for p in &block.params {
            self.next[p.vreg()] = NEVER;
        }
        for n in 0..self.live[b].len() {
            let v = self.live[b][n].0;
            self.next[v as usize] = NEVER;
        }
        Ok(())
    }

    fn state(&self) -> Vec<(u32, u8)> {
        each(self.used)
            .map(|r| (self.holds[r as usize], r))
            .collect()
    }

    fn inst(&mut self, b: usize, i: usize) -> Result<(), String> {
        let m = self.m;
        let ops = self.operands(i);
        let first = m.insts[i].first as usize;
        let before = ProgPoint::before(Inst::new(i));
        // Registers that lose what they hold, and those operands must have.
        let mut hard = bits(m.inst_clobbers(Inst::new(i)));
        let mut fixed_uses = 0u64;
        for op in ops.iter().filter(|o| allocated(o)) {
            if let OperandConstraint::FixedReg(r) = op.constraint() {
                hard |= 1 << bit(r);
                if op.kind() == OperandKind::Use {
                    fixed_uses |= 1 << bit(r);
                }
            }
        }
        // Registers read by this instruction.
        let mut held = 0u64;
        for op in ops.iter().filter(|o| allocated(o)) {
            let r = self.at[op.vreg().vreg()];
            if op.kind() == OperandKind::Use && r != NOWHERE {
                held |= 1 << r;
            }
        }
        // Bring in what must be in a register.
        for (n, op) in ops.iter().enumerate() {
            if op.kind() != OperandKind::Use || !allocated(op) {
                continue;
            }
            let v = op.vreg().vreg() as u32;
            if op.constraint() == OperandConstraint::Reg {
                if self.at[v as usize] == NOWHERE {
                    let r = self.take(v, op.class(), held | fixed_uses)?;
                    self.edits
                        .push((before, LOCAL, Place::Slot(v), Place::Reg(r)));
                    self.read_slot(v, b);
                    self.put(v, r);
                    held |= 1 << r;
                }
                self.allocs[first + n] = Allocation::reg(preg(self.at[v as usize]));
            }
        }
        // Fixed readers: whoever is there moves away first.
        for (n, op) in ops.iter().enumerate() {
            let OperandConstraint::FixedReg(want) = op.constraint() else {
                continue;
            };
            if op.kind() != OperandKind::Use || !allocated(op) {
                continue;
            }
            let v = op.vreg().vreg() as u32;
            let r = bit(want);
            self.allocs[first + n] = Allocation::reg(want);
            if self.at[v as usize] == r {
                continue;
            }
            let other = self.holds[r as usize];
            if other != NONE {
                let free = self.free() & of(want.class()) & !fixed_uses & !held;
                if let Some(to) = self.choose(other, free) {
                    self.edits
                        .push((before, LOCAL, Place::Reg(r), Place::Reg(to)));
                    self.drop(other);
                    self.put(other, to);
                    held |= 1 << to;
                    // Operands already placed read it there.
                    for (k, o) in ops.iter().enumerate() {
                        if o.constraint() == OperandConstraint::Reg
                            && o.kind() == OperandKind::Use
                            && o.vreg().vreg() as u32 == other
                        {
                            self.allocs[first + k] = Allocation::reg(preg(to));
                        }
                    }
                } else if ops.iter().any(|o| {
                    o.vreg().vreg() as u32 == other && o.constraint() == OperandConstraint::Reg
                }) {
                    return Err("an operand in the way of a fixed one".into());
                } else {
                    self.drop(other);
                }
            }
            let from = match self.at[v as usize] {
                NOWHERE => {
                    self.read_slot(v, b);
                    Place::Slot(v)
                }
                from => Place::Reg(from),
            };
            self.edits.push((before, LOCAL, from, Place::Reg(r)));
        }
        for (n, op) in ops.iter().enumerate() {
            match op.constraint() {
                OperandConstraint::Any if allocated(op) && op.kind() == OperandKind::Use => {
                    let v = op.vreg().vreg() as u32;
                    if self.at[v as usize] == NOWHERE {
                        self.allocs[first + n] = Allocation::none();
                        self.slot_operands.push((first + n, v));
                        self.read_slot(v, b);
                    } else {
                        self.allocs[first + n] = Allocation::reg(preg(self.at[v as usize]));
                    }
                }
                _ if !allocated(op) => {
                    if let Some(r) = op.as_fixed_nonallocatable() {
                        self.allocs[first + n] = Allocation::reg(r);
                    }
                }
                _ => {}
            }
        }
        // A cold call gives back its arguments, so one already in its place stays there.
        let here = &self.allocs[first..first + ops.len()];
        for r in m.returned(i, here) {
            hard &= !(1 << bit(r));
        }
        // What this instruction reads last leaves its register.
        for (n, op) in ops.iter().enumerate() {
            if op.kind() == OperandKind::Use && allocated(op) {
                let v = op.vreg().vreg() as u32;
                self.next[v as usize] = self.then[first + n];
                if self.then[first + n] == NEVER {
                    self.drop(v);
                }
            }
        }
        // A result that starts as one of the operands.
        let mut reused = NOWHERE;
        for (n, op) in ops.iter().enumerate() {
            let OperandConstraint::Reuse(k) = op.constraint() else {
                continue;
            };
            let old = ops[k].vreg().vreg() as u32;
            let was = self.allocs[first + k];
            let from = was.as_reg().map_or(NOWHERE, bit);
            let also = |r: u8| {
                ops.iter().enumerate().any(|(j, o)| {
                    j != k
                        && o.kind() == OperandKind::Use
                        && self.allocs[first + j].as_reg().map(bit) == Some(r)
                })
            };
            let r = if from != NOWHERE && self.holds[from as usize] == NONE && !also(from) {
                from
            } else {
                let v = op.vreg().vreg() as u32;
                self.next[v as usize] = self.then[first + n];
                let r = self.take(v, op.class(), held | hard)?;
                debug_assert_ne!(old, v);
                self.edits
                    .push((before, LOCAL, Place::Reg(from), Place::Reg(r)));
                r
            };
            self.allocs[first + k] = Allocation::reg(preg(r));
            self.allocs[first + n] = Allocation::reg(preg(r));
            reused = r;
        }
        // Whatever stays must be out of the registers this instruction changes.
        let mut stay: Vec<(u32, u32)> = each(hard & self.used)
            .map(|r| {
                (
                    self.next[self.holds[r as usize] as usize],
                    self.holds[r as usize],
                )
            })
            .collect();
        stay.sort_unstable();
        for (d, v) in stay {
            let r = self.at[v as usize];
            let mut mine = of(self.class(v)) & self.usable & !hard & !held;
            if reused != NOWHERE {
                mine &= !(1 << reused);
            }
            let free = self.free() & mine;
            let to = self.choose(v, free).or_else(|| {
                let (to, last) = self.furthest(mine)?;
                (last > d).then_some(to)
            });
            // A value read only on rare ways is not worth a move.
            let worth = d < FAR || m.blocks[b].freq < 0.02 || free & mine != 0;
            self.drop(v);
            if let Some(to) = to.filter(|_| worth) {
                let old = self.holds[to as usize];
                if old != NONE {
                    self.drop(old);
                }
                self.edits
                    .push((before, LOCAL, Place::Reg(r), Place::Reg(to)));
                self.put(v, to);
            }
        }
        if matches!(m.insts[i].kind, Kind::ColdCall(..)) {
            let live = |first: usize, pairs: usize| {
                (0..pairs).fold(0, |all, n| {
                    let pair = &self.holds[first + 2 * n..first + 2 * n + 2];
                    all | u32::from(pair.iter().any(|&v| v != NONE)) << n
                })
            };
            let keep = Keep {
                ints: live(0, 8) as u8,
                floats: live(32, 16) as u16,
            };
            self.keeps.insert(i as u32, keep);
        }
        // Results.
        let after = ProgPoint::after(Inst::new(i));
        let mut results = 0u64;
        for (n, op) in ops.iter().enumerate() {
            if op.kind() == OperandKind::Def
                && allocated(op)
                && let OperandConstraint::FixedReg(r) = op.constraint()
            {
                self.allocs[first + n] = Allocation::reg(r);
                results |= 1 << bit(r);
            }
        }
        if reused != NOWHERE {
            results |= 1 << reused;
        }
        for (n, op) in ops.iter().enumerate() {
            if op.kind() != OperandKind::Def || !allocated(op) {
                continue;
            }
            let v = op.vreg().vreg() as u32;
            self.next[v as usize] = self.then[first + n];
            let r = match op.constraint() {
                OperandConstraint::FixedReg(r) => bit(r),
                OperandConstraint::Reuse(_) => reused,
                _ => {
                    // A copy's result likes the register its source had.
                    self.take(v, op.class(), hard | results)?
                }
            };
            results |= 1 << r;
            self.allocs[first + n] = Allocation::reg(preg(r));
            self.put(v, r);
            self.defined[v as usize] = (b as u32, after, r);
        }
        for op in ops {
            if op.kind() == OperandKind::Def && allocated(op) {
                let v = op.vreg().vreg() as u32;
                if self.next[v as usize] == NEVER {
                    self.drop(v);
                }
            }
        }
        Ok(())
    }

    /// Makes each way into a block bring what the block starts with.
    /// First only to learn which slots that reads.
    fn ways(&mut self, write: bool) {
        let m = self.m;
        for n in 0..self.order.len() {
            let b = self.order[n];
            let block = &m.blocks[b];
            let end = self.ends[b].clone();
            for (s, args) in block.succs.iter().zip(&block.args) {
                let s = s.index();
                let to = &m.blocks[s];
                let point = ProgPoint::before(Inst::new(if block.succs.len() == 1 {
                    block.end as usize - 1
                } else {
                    to.start as usize
                }));
                let mut list: Vec<(Place, Place)> = Vec::new();
                let start = std::mem::take(&mut self.starts[s]);
                for &(v, r) in &start {
                    let v = match to.params.iter().position(|p| p.vreg() as u32 == v) {
                        Some(k) => args[k].vreg() as u32,
                        None => v,
                    };
                    let from = self.source(&end, v, b);
                    list.push((from, Place::Reg(r)));
                }
                self.starts[s] = start;
                for (p, a) in to.params.iter().zip(args) {
                    let (p, a) = (p.vreg() as u32, a.vreg() as u32);
                    if self.slotted[p as usize] {
                        let from = self.source(&end, a, b);
                        list.push((from, Place::Slot(p)));
                    }
                }
                let kind = if block.succs.len() == 1 { LEAVE } else { WAY };
                if write {
                    self.ways.push(((point, kind), s, list));
                }
            }
        }
    }

    /// Where the way out of `b`, which ends with `end`, finds `v`.
    fn source(&mut self, end: &[(u32, u8)], v: u32, b: usize) -> Place {
        if let Some(&value) = self.m.known.get(&v) {
            return Place::Int(value);
        }
        if let Some(&(_, r)) = end.iter().find(|e| e.0 == v) {
            return Place::Reg(r);
        }
        self.read_slot(v, b);
        Place::Slot(v)
    }

    /// Does moves as if at once, now that slots are known. Later ones stay later if they can.
    fn together(
        edits: &mut Vec<(ProgPoint, u8, Place, Place)>,
        (point, kind): (ProgPoint, u8),
        list: Vec<(Place, Place)>,
        slot: &Map<u32, usize>,
    ) {
        // Values that share a slot are in the same place.
        let spot = |p: Place| match p {
            Place::Reg(r) => (0, r as usize),
            Place::Slot(v) => (1, slot.get(&v).copied().unwrap_or(0)),
            Place::Int(_) => (2, 0),
        };
        let mut moves = list;
        moves.retain(|&(from, to)| spot(from) != spot(to));
        while !moves.is_empty() {
            // One whose target nobody still reads.
            let ready = moves
                .iter()
                .position(|&(_, to)| !moves.iter().any(|&(from, _)| spot(from) == spot(to)));
            if let Some(n) = ready {
                let (from, to) = moves.remove(n);
                edits.push((point, kind, from, to));
                continue;
            }
            // Between slots, and from a constant to one, the scratch register is in use.
            let slots =
                |e: &&(Place, Place)| matches!(e, (Place::Slot(_) | Place::Int(_), Place::Slot(_)));
            let from = moves
                .iter()
                .map(|m| m.0)
                .find(|m| !matches!(m, Place::Int(_)));
            let Some(from) = from else { break };
            let temp = match from {
                Place::Reg(r) if !moves.iter().any(|e| slots(&e)) => {
                    Place::Reg(SCRATCH[(r >= 32) as usize])
                }
                _ => Place::Slot(TEMP),
            };
            edits.push((point, kind, from, temp));
            for entry in moves.iter_mut().filter(|e| spot(e.0) == spot(from)) {
                entry.0 = temp;
            }
        }
    }

    /// Whether arguments for parameter `v` of block `b` are mostly in slots.
    fn slot_on_ways(&self, v: u32, b: usize) -> bool {
        let block = &self.m.blocks[b];
        let Some(k) = block.params.iter().position(|p| p.vreg() as u32 == v) else {
            return false;
        };
        let (mut slots, mut all) = (0.0, 0.0);
        for p in block.preds.iter().map(|p| p.index()) {
            let from = &self.m.blocks[p];
            for (s, args) in from.succs.iter().zip(&from.args) {
                if s.index() == b && self.place[p] != NONE {
                    let a = args[k].vreg() as u32;
                    let weight = from.freq.min(block.freq);
                    all += weight;
                    let held =
                        self.m.known.contains_key(&a) || self.ends[p].iter().any(|e| e.0 == a);
                    if !held {
                        slots += weight;
                    }
                }
            }
        }
        slots * 2.0 > all
    }

    /// Stores each value that has a slot where that costs least: after its definition, or at
    /// the start of blocks it is still in a register in, that together lead to every reload.
    fn stores(&mut self) {
        let mut all: Vec<u32> = self.reads.keys().copied().collect();
        all.sort_unstable();
        for v in all {
            if self.slotted[v as usize] {
                continue;
            }
            let (home, point, reg) = self.defined[v as usize];
            let home = home as usize;
            // The blocks from the reloads up to the definition, deepest first.
            let mut needed: Map<usize, (bool, f32)> = Map::default();
            for &b in &self.reads[&v] {
                let mut b = b as usize;
                needed.entry(b).or_insert((false, 0.0)).0 = true;
                while b != home {
                    b = self.idom[b];
                    if needed.contains_key(&b) {
                        break;
                    }
                    needed.insert(b, (false, 0.0));
                }
            }
            let mut nodes: Vec<usize> = needed.keys().copied().collect();
            nodes.sort_unstable_by_key(|&b| (std::cmp::Reverse(self.depth[b]), b));
            let mut here: Map<usize, u8> = Map::default();
            for &b in &nodes {
                let (reads, below) = needed[&b];
                let below = if reads { f32::INFINITY } else { below };
                let (cost, r) = if b == home {
                    (self.m.blocks[b].freq, Some(reg))
                } else {
                    match self.starts[b].iter().find(|e| e.0 == v) {
                        Some(&(_, r)) => (self.m.blocks[b].freq, Some(r)),
                        None => (f32::INFINITY, None),
                    }
                };
                let cost = if let (Some(r), true) = (r, cost <= below) {
                    here.insert(b, r);
                    cost
                } else {
                    below
                };
                if b != home
                    && let Some(up) = needed.get_mut(&self.idom[b])
                {
                    up.1 += cost;
                }
            }
            // From the top: a store covers everything below it.
            let mut covered: std::collections::HashSet<usize> = Default::default();
            for &b in nodes.iter().rev() {
                if b != home && covered.contains(&self.idom[b]) {
                    covered.insert(b);
                } else if let Some(&r) = here.get(&b) {
                    covered.insert(b);
                    // A parameter whose argument is often in a slot already gets its own on the
                    // ways in: where the two share one, that takes nothing.
                    if b == home && self.slot_on_ways(v, home) {
                        self.slotted[v as usize] = true;
                        continue;
                    }
                    let point = if b == home {
                        point
                    } else {
                        ProgPoint::before(Inst::new(self.m.blocks[b].start as usize))
                    };
                    self.edits
                        .push((point, STORE, Place::Reg(r), Place::Slot(v)));
                }
            }
        }
    }

    /// Gives slots to the values that need one; returns their number. A parameter shares its
    /// argument's where the two never matter in the same block; other values, where the
    /// stretches of blocks they matter in are apart.
    fn slots(&mut self, slot: &mut Map<u32, usize>) -> usize {
        // The blocks in which each value's slot must hold it.
        let mut present: Map<u32, Vec<u32>> = Map::new();
        for &v in self.reads.keys() {
            present.insert(v, Vec::new());
        }
        for v in 0..self.m.vregs as u32 {
            if self.slotted[v as usize] {
                present.insert(v, Vec::new());
            }
        }
        for (n, &b) in self.order.iter().enumerate() {
            for (v, _) in &self.live[b] {
                if let Some(list) = present.get_mut(v) {
                    list.push(n as u32);
                }
            }
        }
        for (&v, list) in &mut present {
            list.push(self.place[self.defined[v as usize].0 as usize]);
            for &b in self.reads.get(&v).into_iter().flatten() {
                list.push(self.place[b as usize]);
            }
            list.sort_unstable();
            list.dedup();
        }
        let mut pairs: Vec<(f32, u32, u32)> = Vec::new();
        for &b in &self.order {
            let block = &self.m.blocks[b];
            for (s, args) in block.succs.iter().zip(&block.args) {
                for (p, a) in self.m.blocks[s.index()].params.iter().zip(args) {
                    let (p, a) = (p.vreg() as u32, a.vreg() as u32);
                    if self.slotted[p as usize] && present.contains_key(&a) {
                        pairs.push((block.freq, p, a));
                    }
                }
            }
        }
        pairs.sort_by(|a, b| b.0.total_cmp(&a.0).then((a.1, a.2).cmp(&(b.1, b.2))));
        for v in present.keys() {
            self.group[*v as usize] = *v;
        }
        for (_, p, a) in pairs {
            let (p, a) = (self.find(p), self.find(a));
            if p == a || !apart(&present[&p], &present[&a]) {
                continue;
            }
            let mut all = present.remove(&p).unwrap_or_default();
            if let Some(list) = present.get_mut(&a) {
                list.append(&mut all);
                list.sort_unstable();
            }
            self.group[p as usize] = a;
        }
        // Stretches, with the blocks that write a parameter's slot on their way out.
        let mut span: Map<u32, (u32, u32)> = present
            .iter()
            .map(|(&v, list)| (v, (list[0], list[list.len() - 1])))
            .collect();
        for n in 0..self.order.len() {
            let block = &self.m.blocks[self.order[n]];
            for s in &block.succs {
                for p in &self.m.blocks[s.index()].params {
                    if self.slotted[p.vreg()] {
                        let g = self.find(p.vreg() as u32);
                        if let Some(e) = span.get_mut(&g) {
                            *e = (e.0.min(n as u32), e.1.max(n as u32));
                        }
                    }
                }
            }
        }
        let mut list: Vec<(u32, u32, u32)> = span.iter().map(|(&v, s)| (s.0, s.1, v)).collect();
        list.sort_unstable();
        // Until when each slot is taken, floats and integers apart.
        let mut taken: [Vec<(u32, usize)>; 2] = [Vec::new(), Vec::new()];
        // The first two are for breaking cycles.
        let mut slots = 2usize;
        slot.insert(TEMP, 0);
        for (first, last, v) in list {
            let float = self.class(v) != RegClass::Int;
            let pool = &mut taken[float as usize];
            let index = match pool.iter_mut().find(|e| e.0 < first) {
                Some(e) => {
                    e.0 = last;
                    e.1
                }
                None => {
                    if float {
                        slots = slots.next_multiple_of(2);
                    }
                    pool.push((last, slots));
                    slots += if float { 2 } else { 1 };
                    slots - if float { 2 } else { 1 }
                }
            };
            slot.insert(v, index);
        }
        let all: Vec<u32> = self.reads.keys().copied().collect();
        for v in all.into_iter().chain(
            (0..self.m.vregs as u32)
                .filter(|&v| self.slotted[v as usize])
                .collect::<Vec<_>>(),
        ) {
            let g = self.find(v);
            if let Some(&n) = slot.get(&g) {
                slot.insert(v, n);
            }
        }
        if slots == 2 { 0 } else { slots }
    }

    /// Writes the result down.
    fn finish(mut self) -> Allocated {
        let mut slot = Map::new();
        let slots = self.slots(&mut slot);
        let ways = std::mem::take(&mut self.ways);
        // What most ways into a block do comes last, so they can share it.
        let mut slot_of = vec![0; self.m.vregs];
        for (&v, &n) in slot.iter().filter(|e| *e.0 != TEMP) {
            slot_of[v as usize] = n as u32;
        }
        let spot = |p: Place| match p {
            Place::Slot(v) => Place::Slot(slot_of[v as usize]),
            other => other,
        };
        let mut count: std::collections::HashMap<(usize, Place, Place), u32> = Default::default();
        for (_, s, list) in &ways {
            for &(from, to) in list {
                *count.entry((*s, spot(from), spot(to))).or_default() += 1;
            }
        }
        for (at, s, mut list) in ways {
            list.sort_by_cached_key(|&(from, to)| (count[&(s, spot(from), spot(to))], spot(to)));
            Self::together(&mut self.edits, at, list, &slot);
        }
        let stack = |v: u32| Allocation::stack(SpillSlot::new(slot.get(&v).copied().unwrap_or(0)));
        for &(n, v) in &self.slot_operands {
            self.allocs[n] = stack(v);
        }
        // Loads are listed in the order made; a sort by point and kind keeps that.
        self.edits.sort_by_key(|e| (e.0, e.1));
        let place = |p: Place| match p {
            Place::Reg(r) => Allocation::reg(preg(r)),
            Place::Slot(v) => stack(v),
            Place::Int(_) => Allocation::none(),
        };
        let mut edits = Vec::with_capacity(self.edits.len());
        for (point, _, from, to) in std::mem::take(&mut self.edits) {
            if let (Place::Slot(a), Place::Slot(b)) = (from, to) {
                if slot.get(&a) != slot.get(&b) {
                    let of = if a == TEMP { b } else { a };
                    let float = self.class(of) != RegClass::Int;
                    let temp = Allocation::reg(preg(SCRATCH[float as usize]));
                    edits.push((
                        point,
                        Edit::Move {
                            from: stack(a),
                            to: temp,
                        },
                    ));
                    edits.push((
                        point,
                        Edit::Move {
                            from: temp,
                            to: stack(b),
                        },
                    ));
                }
                continue;
            }
            if let Place::Int(value) = from {
                let to = place(to);
                edits.push((point, Edit::Set { value, to }));
                continue;
            }
            let (from, to) = (place(from), place(to));
            if from != to {
                edits.push((point, Edit::Move { from, to }));
            }
        }
        let mut allocs = Vec::with_capacity(self.allocs.len());
        let mut starts = Vec::with_capacity(self.m.insts.len());
        for inst in &self.m.insts {
            starts.push(allocs.len() as u32);
            let first = inst.first as usize;
            allocs.extend_from_slice(&self.allocs[first..first + inst.count as usize]);
        }
        Allocated {
            num_spillslots: slots,
            edits,
            allocs,
            first: starts,
        }
    }
}

/// The registers in a set, lowest first.
fn each(mut set: u64) -> impl Iterator<Item = u8> {
    std::iter::from_fn(move || {
        let r = set.trailing_zeros() as u8;
        set &= set.wrapping_sub(1);
        (r < 64).then_some(r)
    })
}

/// Weights of moves as integers, so that equal ones are equal.
const SCALE: f32 = 65536.0;
/// What a move saved later is worth next to one saved now. At 1, values move to where they
/// end up at frequent joins already, which only the rare ways out of there gain from.
const LATER: f32 = 0.75;

/// A value at the start of a block, and the moves each register would save it.
struct Want {
    v: u32,
    /// When it is read next.
    next: u32,
    choices: Vec<(u8, i64)>,
    /// Which of the choices it got.
    got: Option<usize>,
}

/// What a value would lose by its next best choice, saves by this one, and when it is read.
type Claim = (i64, i64, std::cmp::Reverse<u32>);

impl Want {
    fn saves(&self) -> i64 {
        self.got.map_or(0, |n| self.choices[n].1)
    }
}

/// What saving moves `often` times is worth. Deep loops run beyond any count, and the sum over all
/// values must still fit.
fn weight(often: f32) -> i64 {
    ((often * SCALE) as i64).min(1 << 50)
}

/// Gives each value one of the registers it wants so that together they save many moves.
/// The value that would lose most by its next best choice goes first; then two values
/// change places where that saves more. No outcome depends on how values are numbered,
/// unless all else is equal.
fn settle(wants: &mut [Want]) {
    // Between equal choices, the register others want least.
    let mut asked = [0i64; 64];
    for &(r, w) in wants.iter().flat_map(|w| &w.choices) {
        asked[r as usize] += w;
    }
    for want in &mut *wants {
        if want.choices.len() == 1 {
            continue;
        }
        want.choices
            .sort_unstable_by_key(|&(r, w)| (std::cmp::Reverse(w), asked[r as usize] - w, r));
    }
    // Mostly each wants another one.
    let mut best = 0u64;
    if (wants.iter()).all(|w| {
        let r = 1 << w.choices[0].0;
        best & r == 0 && {
            best |= r;
            true
        }
    }) {
        for want in wants {
            want.got = Some(0);
        }
        return;
    }
    let mut owner = [usize::MAX; 64];
    let mut open: Vec<usize> = (0..wants.len()).collect();
    while !open.is_empty() {
        // Who leads for each register: what it would lose, saves and reads soonest.
        let mut leads: [Option<(Claim, usize, usize)>; 64] = [None; 64];
        open.retain(|&n| {
            let want = &wants[n];
            let mut free = (want.choices.iter().enumerate())
                .filter(|(_, c)| owner[c.0 as usize] == usize::MAX)
                .map(|(k, &(r, w))| (k, r, w));
            let Some((k, r, w)) = free.next() else {
                return false;
            };
            let loses = w - free.next().map_or(0, |c| c.2);
            let claim = (loses, w, std::cmp::Reverse(want.next));
            let lead = &mut leads[r as usize];
            if lead.is_none_or(|l| claim > l.0) {
                *lead = Some((claim, n, k));
            }
            true
        });
        for (r, lead) in leads.iter().enumerate() {
            if let &Some((_, n, k)) = lead {
                owner[r] = n;
                wants[n].got = Some(k);
            }
        }
        open.retain(|&n| wants[n].got.is_none());
    }
    for n in 0..wants.len() {
        for k in 0..wants[n].choices.len() {
            let (r, w) = wants[n].choices[k];
            let has = wants[n].saves();
            if w <= has {
                break;
            }
            let left = wants[n].got.map(|k| wants[n].choices[k].0);
            let holder = owner[r as usize];
            // Whoever has it takes the best that is free then, what this one leaves included.
            let mut instead = None;
            if let Some(other) = wants.get(holder) {
                instead = other.choices.iter().position(|c| {
                    Some(c.0) == left || (c.0 != r && owner[c.0 as usize] == usize::MAX)
                });
                let then = instead.map_or(0, |k| other.choices[k].1);
                if w - has <= other.saves() - then {
                    continue;
                }
            }
            if let Some(left) = left {
                owner[left as usize] = usize::MAX;
            }
            if let Some(other) = wants.get_mut(holder) {
                other.got = instead;
                if let Some(k) = instead {
                    owner[other.choices[k].0 as usize] = holder;
                }
            }
            owner[r as usize] = n;
            wants[n].got = Some(k);
            break;
        }
    }
}

fn of(class: RegClass) -> u64 {
    if class == RegClass::Int { INTS } else { !INTS }
}

fn allocated(op: &Operand) -> bool {
    op.as_fixed_nonallocatable().is_none()
}

/// Whether two sorted lists have nothing in common.
fn apart(a: &[u32], b: &[u32]) -> bool {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settled(wants: &[&[(u8, i64)]]) -> Vec<Option<u8>> {
        let mut wants: Vec<Want> = (0..)
            .zip(wants)
            .map(|(v, choices)| Want {
                v,
                next: 0,
                choices: choices.to_vec(),
                got: None,
            })
            .collect();
        settle(&mut wants);
        let got = |w: &Want| w.got.map(|n| w.choices[n].0);
        wants.iter().map(got).collect()
    }

    /// Two values want one register equally: the one with nowhere else to go gets it,
    /// whichever comes first.
    #[test]
    fn equal_votes() {
        let one: &[(u8, i64)] = &[(3, 10)];
        let two: &[(u8, i64)] = &[(3, 10), (4, 9)];
        assert_eq!(settled(&[two, one]), [Some(4), Some(3)]);
        assert_eq!(settled(&[one, two]), [Some(3), Some(4)]);
        // Between equal registers, the one nobody else wants.
        let even: &[(u8, i64)] = &[(3, 10), (4, 10)];
        assert_eq!(settled(&[even, one]), [Some(4), Some(3)]);
        assert_eq!(settled(&[one, even]), [Some(3), Some(4)]);
    }

    /// Nobody shares a register, and what is saved comes close to the most possible.
    #[test]
    fn near_the_best() {
        fn best(lists: &[Vec<(u8, i64)>], taken: u64) -> i64 {
            let Some((list, rest)) = lists.split_first() else {
                return 0;
            };
            let with = (list.iter())
                .filter(|c| taken & 1 << c.0 == 0)
                .map(|c| c.1 + best(rest, taken | 1 << c.0));
            with.fold(best(rest, taken), i64::max)
        }
        let mut seed = 1u64;
        let mut below = |n: u64| {
            seed = (seed.wrapping_mul(6_364_136_223_846_793_005))
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        };
        let (mut ours, mut most) = (0, 0);
        for _ in 0..2000 {
            let lists: Vec<Vec<(u8, i64)>> = (0..1 + below(6))
                .map(|_| {
                    let mut list: Vec<(u8, i64)> = (0..1 + below(4))
                        .map(|_| (below(6) as u8, 1 + below(9) as i64))
                        .collect();
                    list.sort_unstable();
                    list.dedup_by_key(|c| c.0);
                    list
                })
                .collect();
            let views: Vec<_> = lists.iter().map(|l| &l[..]).collect();
            let mut seen = 0u64;
            for (list, r) in lists.iter().zip(settled(&views)) {
                if let Some(r) = r {
                    assert_eq!(seen & 1 << r, 0);
                    seen |= 1 << r;
                    ours += list.iter().find(|c| c.0 == r).map_or(0, |c| c.1);
                }
            }
            most += best(&lists, 0);
        }
        assert!(ours * 100 >= most * 97, "{ours} of {most}");
    }
}
