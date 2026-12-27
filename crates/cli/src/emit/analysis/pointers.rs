//! The addresses a block builds from its registers (spec 05 §10.3, memory groups): which
//! accesses reach the same root value, the span each root's accesses cover, and which register
//! holds an address at a known distance from a root before each instruction. A backend checks a
//! root's span once and reaches its accesses without further checks, either wherever they are
//! in the block (`plan_pointers`) or in one run of instructions under one test (`run`).
use super::registers::int_masks;
use crate::lift::Instruction;
use alchemii_ppc::{Alu, Assign, Op, Special, Transfer, TransferKind, Value};
use std::ops::Range;

/// What a backend's checks can cover.
pub(in crate::emit) struct Limits {
    /// The most bytes from the first to the last access of a root, and to the last store.
    pub span: i32,
    pub store_span: i32,
    /// Whether to follow addresses through register copies and carrying additions.
    pub copies: bool,
    /// Whether a multiple-register transfer can join.
    pub multiples: bool,
}

/// A value from which addresses are built: zero, or what a register had at some point.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::emit) struct Root {
    /// Byte offsets from the value that the block accesses.
    pub span: Range<i32>,
    pub stores: Option<Range<i32>>,
    /// The offset modulo 4 of every access that must be aligned.
    pub aligned: Option<i32>,
    pub loads: bool,
    /// The first quantization register formats to check, in its own layout.
    pub formats: u32,
    /// How many accesses there are. A multiple transfer is several words, so it counts twice.
    pub accesses: usize,
    /// The last instruction that accesses through the root.
    pub last: usize,
    repeats: bool,
}

/// A root and the distance from it. Root 0 is address zero and root `r + 1` is what register
/// `r` held at the start.
pub(in crate::emit) type Place = (usize, i32);
const ENTRY_ROOTS: usize = 33;

/// The roots of one block body and how its accesses and registers relate to them.
#[derive(Debug, Default)]
pub(in crate::emit) struct PointerPlan {
    pub roots: Vec<Root>,
    /// The address of each instruction's access, where a check of its root's span is worth
    /// making for it.
    pub at: Vec<Option<Place>>,
    /// What each register holds before each instruction.
    pub holds: Vec<[Place; 32]>,
}

/// Consecutive instructions whose accesses share one test of all their roots.
pub(in crate::emit) struct Run {
    /// Indexed as `Place` is. Those without accesses are not part of the run.
    pub roots: Vec<Root>,
    /// The address of each instruction's access, up to the last access.
    pub at: Vec<Option<Place>>,
    /// How many instructions could have continued the run, had more accesses followed.
    pub reach: usize,
}

fn cover(span: &Range<i32>, more: &Range<i32>, limit: i32) -> Option<Range<i32>> {
    let all = span.start.min(more.start)..span.end.max(more.end);
    (all.end.checked_sub(all.start)? <= limit).then_some(all)
}

/// The width of an access a group can make itself, and whether it must be aligned.
fn access(op: Transfer) -> Option<(u8, bool)> {
    match op.kind {
        TransferKind::Quantized { gqr: 0, single } => Some((if single { 4 } else { 8 }, true)),
        TransferKind::Float(width) => Some((width, true)),
        TransferKind::Unsigned(width @ (1 | 2 | 4)) | TransferKind::Reverse(width @ (2 | 4)) => {
            Some((width, false))
        }
        TransferKind::SignedHalf => Some((2, false)),
        // Every register from the first to r31, one aligned word each.
        TransferKind::Multiple => Some((4 * (32 - op.register), true)),
        _ => None,
    }
}

impl Root {
    /// Add an access, unless one check cannot cover it too.
    fn add(&mut self, index: usize, op: Transfer, place: i32, limits: &Limits) -> bool {
        let Some((width, aligned)) = access(op) else {
            return false;
        };
        let Some(end) = place.checked_add(width.into()) else {
            return false;
        };
        let new = place..end;
        let first = self.accesses == 0;
        let Some(span) = cover(if first { &new } else { &self.span }, &new, limits.span) else {
            return false;
        };
        let modulo = place & 3;
        if aligned && self.aligned.is_some_and(|known| known != modulo) {
            return false;
        }
        if op.store {
            let stores = self.stores.as_ref().unwrap_or(&new);
            let Some(stores) = cover(stores, &new, limits.store_span) else {
                return false;
            };
            self.repeats |= !op.update && self.stores.as_ref() == Some(&new);
            self.stores = Some(stores);
        } else {
            self.loads = true;
        }
        if aligned {
            self.aligned = Some(modulo);
        }
        if matches!(op.kind, TransferKind::Quantized { .. }) {
            self.formats |= if op.store { 7 } else { 7 << 16 };
        }
        self.span = span;
        self.accesses += if op.kind == TransferKind::Multiple {
            2
        } else {
            1
        };
        self.last = index;
        true
    }

    /// Storing to one address again and again is how code feeds the gather pipe, which has
    /// its own path.
    fn feeds_pipe(&self) -> bool {
        self.repeats && !self.loads && self.stores.as_ref().is_some_and(|s| s.len() <= 8)
    }
}

/// The roots found so far and what each register holds.
struct Walk<'a> {
    limits: &'a Limits,
    roots: Vec<Root>,
    holds: [Place; 32],
}

impl<'a> Walk<'a> {
    fn new(limits: &'a Limits) -> Self {
        Self {
            limits,
            roots: vec![Root::default(); ENTRY_ROOTS],
            holds: std::array::from_fn(|r| (r + 1, 0)),
        }
    }

    fn fresh(&mut self) -> Place {
        self.roots.push(Root::default());
        (self.roots.len() - 1, 0)
    }

    /// The address of an access a group can make.
    fn place(&self, op: Transfer) -> Option<Place> {
        let Value::Imm(offset) = op.address.offset else {
            return None;
        };
        access(op)?;
        if op.kind == TransferKind::Multiple && !self.limits.multiples {
            return None;
        }
        let (root, from) = op
            .address
            .base
            .map_or((0, 0), |r| self.holds[usize::from(r)]);
        Some((root, from.wrapping_add(offset as i32)))
    }

    /// Update what the registers hold after `ins`, which accesses `place`.
    fn step(&mut self, ins: &Instruction, place: Option<Place>) {
        let moved = match ins.op {
            Op::Assign(Assign {
                op: Alu::Add,
                dst,
                a,
                b: Value::Imm(by),
                carry_in: false,
                carry_out,
                overflow,
                record,
            }) if self.limits.copies || !(carry_out || overflow || record) => {
                let from = match a {
                    Value::Reg(from) => Some(self.holds[usize::from(from)]),
                    Value::Imm(from) => Some((0, from as i32)),
                    Value::Carry => None,
                };
                from.map(|(root, at)| (dst, (root, at.wrapping_add(by as i32))))
            }
            Op::Assign(Assign {
                op: Alu::Or,
                dst,
                a: Value::Reg(a),
                b: Value::Reg(b),
                ..
            }) if a == b && self.limits.copies => Some((dst, self.holds[usize::from(a)])),
            Op::Memory(op) if op.update => op.address.base.zip(place),
            _ => None,
        };
        let written = int_masks(ins).1;
        for r in 0..32u8 {
            if written & (1 << r) != 0 {
                self.holds[usize::from(r)] = match moved {
                    Some((to, place)) if to == r => place,
                    _ => self.fresh(),
                };
            }
        }
    }
}

/// A special register that has no part in what the checks find.
fn plain(special: Special) -> bool {
    matches!(
        special,
        Special::Spr(1 | 8 | 9) | Special::Cr | Special::CrMask(_) | Special::XerToCr(_)
    )
}

/// Follow the addresses that `ops`, the body of one block, builds from its registers.
pub(in crate::emit) fn plan_pointers(ops: &[Instruction], limits: &Limits) -> PointerPlan {
    let mut walk = Walk::new(limits);
    let mut plan = PointerPlan::default();
    for (index, ins) in ops.iter().enumerate() {
        let mut place = None;
        if let Op::Memory(op) = ins.op
            && let Some((root, to)) = walk.place(op)
        {
            place = Some((root, to));
            if !walk.roots[root].add(index, op, to, limits) {
                let next = walk.fresh().0;
                if let Some(base) = op.address.base {
                    walk.holds[usize::from(base)].0 = next;
                }
                let added = walk.roots[next].add(index, op, to, limits);
                place = added.then_some((next, to));
            }
        }
        plan.holds.push(walk.holds);
        plan.at.push(place);
        walk.step(ins, place);
        if matches!(ins.op, Op::Special { write: true, special, .. } if !plain(special)) {
            // A control register may change what the checks found.
            walk.holds = std::array::from_fn(|_| walk.fresh());
        }
    }
    plan.roots = walk.roots;
    // One access is as cheap without a pointer.
    for place in &mut plan.at {
        *place = place.filter(|&(root, _)| {
            let root = &plan.roots[root];
            root.accesses > 1 && !root.feeds_pipe()
        });
    }
    plan
}

/// The run of accesses that `ops` starts with, through at most `most` roots that are known
/// before it. `joins` tells whether a float operation can join. It also sees each access
/// that has joined, in order.
pub(in crate::emit) fn run(
    ops: &[Instruction],
    limits: &Limits,
    most: usize,
    mut joins: impl FnMut(&Instruction) -> bool,
) -> Option<Run> {
    if !matches!(ops.first()?.op, Op::Memory(_) | Op::Assign(_)) {
        return None;
    }
    let mut walk = Walk::new(limits);
    let (mut at, mut reach, mut end) = (Vec::new(), 0, 0);
    for (index, ins) in ops.iter().enumerate() {
        let mut place = None;
        match ins.op {
            Op::Memory(op) => {
                place = walk.place(op).filter(|place| place.0 < ENTRY_ROOTS);
                let Some((root, to)) = place else {
                    break;
                };
                let used = walk.roots.iter().filter(|root| root.accesses > 0).count();
                if walk.roots[root].accesses == 0 && used >= most
                    || !walk.roots[root].add(index, op, to, limits)
                {
                    break;
                }
                joins(ins);
                end = index + 1;
            }
            Op::Float(_) if joins(ins) => {}
            Op::Assign(_)
            | Op::Rotate { .. }
            | Op::Compare { .. }
            | Op::CrBit { .. }
            | Op::CrField { .. }
            | Op::Noop { supervisor: false }
            | Op::Cache { .. } => {}
            Op::Special { special, .. } if plain(special) => {}
            _ => break,
        }
        at.push(place);
        reach = index + 1;
        walk.step(ins, place);
    }
    walk.roots.truncate(ENTRY_ROOTS);
    at.truncate(end);
    let accesses: usize = walk.roots.iter().map(|root| root.accesses).sum();
    (accesses > 1).then_some(Run {
        roots: walk.roots,
        at,
        reach,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        span: 4096,
        store_span: 512,
        copies: true,
        multiples: true,
    };

    fn plan_pointers(ops: &[Instruction]) -> PointerPlan {
        super::plan_pointers(ops, &LIMITS)
    }

    fn block(words: &[u32]) -> Vec<Instruction> {
        words
            .iter()
            .map(|&word| Instruction {
                op: alchemii_ppc::lower(word),
                word,
            })
            .collect()
    }

    fn d(op: u32, r: u32, base: u32, offset: i32) -> u32 {
        op << 26 | r << 21 | base << 16 | (offset as u32 & 0xffff)
    }

    const LWZ: u32 = 32;
    const STW: u32 = 36;
    const STWU: u32 = 37;
    const ADDI: u32 = 14;
    const LFS: u32 = 48;
    const MR_31_1: u32 = 0x7c3f_0b78;

    #[test]
    fn follows_one_address_through_updates_copies_and_additions() {
        let plan = plan_pointers(&block(&[
            d(STWU, 1, 1, -32),
            MR_31_1,
            d(ADDI, 3, 31, 8),
            d(STW, 4, 3, 4),
            d(LWZ, 5, 1, 20),
        ]));
        assert_eq!(plan.at[0], Some((2, -32)));
        assert_eq!(plan.at[3], Some((2, -20)));
        assert_eq!(plan.at[4], Some((2, -12)));
        assert_eq!(plan.roots[2].span, -32..-8);
        assert_eq!(plan.roots[2].stores, Some(-32..-16));
    }

    #[test]
    fn a_loaded_base_is_a_new_address() {
        let plan = plan_pointers(&block(&[
            d(LWZ, 3, 4, 0),
            d(LWZ, 5, 3, 0),
            d(LWZ, 3, 3, 8),
            d(LWZ, 6, 3, 0),
            d(LWZ, 7, 3, 4),
            d(LWZ, 8, 4, 4),
        ]));
        let root = |index: usize| plan.at[index].expect("planned").0;
        assert_eq!(root(1), root(2));
        assert_eq!(root(3), root(4));
        assert_ne!(root(1), root(3));
        assert_eq!(root(0), root(5));
    }

    #[test]
    fn one_check_stays_small_and_aligned() {
        // Too far apart for one read of the watched blocks, then for one check at all.
        let plan = plan_pointers(&block(&[
            d(STW, 4, 3, 0),
            d(STW, 4, 3, 4),
            d(STW, 4, 3, 600),
            d(STW, 4, 3, 604),
            d(LWZ, 4, 3, 8000),
            d(LWZ, 4, 3, 8004),
        ]));
        let roots: Vec<usize> = plan.at.iter().flatten().map(|place| place.0).collect();
        assert_eq!(roots.len(), 6);
        assert!(roots[0] == roots[1] && roots[2] == roots[3] && roots[4] == roots[5]);
        assert!(roots[0] != roots[2] && roots[2] != roots[4]);
        // Float accesses fault unless aligned, so they share a check only modulo 4.
        let plan = plan_pointers(&block(&[
            d(LFS, 1, 3, 0),
            d(LFS, 1, 3, 4),
            d(LFS, 1, 3, 6),
            d(LFS, 1, 3, 10),
        ]));
        assert_eq!(plan.at[0].map(|p| p.0), plan.at[1].map(|p| p.0));
        assert_ne!(plan.at[1].map(|p| p.0), plan.at[2].map(|p| p.0));
        assert_eq!(plan.at[2].map(|p| p.0), plan.at[3].map(|p| p.0));
    }

    #[test]
    fn a_multiple_transfer_is_worth_a_pointer_alone() {
        const STMW: u32 = 47;
        let plan = plan_pointers(&block(&[d(STMW, 27, 1, 20), d(STMW, 26, 3, 2)]));
        assert_eq!(plan.at[0], Some((2, 20)));
        assert_eq!(plan.roots[2].span, 20..40);
        assert_eq!(plan.roots[2].stores, Some(20..40));
        assert_eq!(plan.roots[2].aligned, Some(0));
        assert_eq!(plan.at[1], Some((4, 2)));
        assert_eq!(plan.roots[4].aligned, Some(2));
    }

    #[test]
    fn leaves_the_gather_pipe_and_single_accesses_alone() {
        let plan = plan_pointers(&block(&[
            d(STW, 4, 30, 0),
            d(STW, 5, 30, 0),
            d(STW, 6, 30, 0),
            d(LWZ, 7, 8, 0),
        ]));
        assert_eq!(plan.at, [None; 4]);
    }
    #[test]
    fn counting_in_memory_is_not_the_gather_pipe() {
        let plan = plan_pointers(&block(&[
            d(LWZ, 4, 3, 0),
            d(STW, 4, 3, 0),
            d(LWZ, 4, 3, 0),
            d(STW, 4, 3, 0),
        ]));
        assert_eq!(plan.at, [Some((4, 0)); 4]);
    }

    #[test]
    fn constant_addresses_share_a_root() {
        const LIS: u32 = 15;
        let plan = plan_pointers(&block(&[
            d(LIS, 3, 0, 0x8034),
            d(LIS, 4, 0, 0x8035),
            d(LWZ, 5, 3, 0x7ff0),
            d(LWZ, 6, 4, -0x7ff0),
        ]));
        let at = 0x8034_7ff0u32 as i32;
        assert_eq!(plan.at[2..], [Some((0, at)), Some((0, at + 32))]);
    }

    #[test]
    fn a_run_ends_where_one_test_cannot_cover_the_next_access() {
        let words = [
            d(ADDI, 6, 3, 8),
            d(LWZ, 7, 6, 0),
            d(STW, 7, 4, 0),
            d(LWZ, 3, 3, 0),
            d(ADDI, 8, 8, 1),
            d(LWZ, 7, 3, 0),
        ];
        let ops = block(&words);
        // The last load needs the value that the fourth instruction loads.
        let whole = run(&ops, &LIMITS, 4, |_| false).expect("a run");
        assert_eq!(whole.at, [None, Some((4, 8)), Some((5, 0)), Some((4, 0))]);
        assert_eq!(whole.roots[4].span, 0..12);
        assert_eq!(whole.reach, 5);
        // Two loads through one register remain when the store's root is one too many.
        assert!(run(&ops, &LIMITS, 1, |_| false).is_none());
        // Copies are followed only on request.
        let copy = block(&[MR_31_1, d(LWZ, 3, 31, 0), d(LWZ, 4, 31, 4)]);
        assert!(run(&copy, &LIMITS, 4, |_| false).is_some());
        let exact = Limits {
            copies: false,
            ..LIMITS
        };
        assert!(run(&copy, &exact, 4, |_| false).is_none());
    }
}
