//! Drops moves to and from the stack that change nothing.
//!
//! The allocator gives each value a slot of its own, so where a parameter gets the slot of what
//! it is given, or a value comes back that is still in some register, it stores what the slot
//! holds or loads what a register holds. This follows which registers equal which slots along
//! every way through the function.

use super::alloc::Keeps;
use super::inst::{Allocated, Edit, Kind, Machine};
use regalloc2::{Allocation, Function, Inst, InstPosition, OperandKind, PReg, ProgPoint, RegClass};

/// For each slot, the registers that hold what it does: integers from bit 0, floats from 32.
/// In order of the slots, without those no register equals.
type Facts = Vec<(u32, u64)>;

const FLOATS: u64 = !0 << 32;
/// Saved by any callee, whole.
const SAVED: u64 = 0x1ff8_0000;
/// Written between the instructions without a word of it: x16 to x18, x29 to sp, v31.
const PASSING: u64 = 0xe007_0000 | 1 << 63;
const ROUNDS: usize = 12;

fn bit(r: PReg) -> u64 {
    1 << (r.hw_enc() + if r.class() == RegClass::Int { 0 } else { 32 })
}

fn forget(facts: &mut Facts, regs: u64) {
    if facts.iter().any(|f| f.1 & regs != 0) {
        facts.retain_mut(|f| {
            f.1 &= !regs;
            f.1 != 0
        });
    }
}

fn equals(facts: &Facts, slot: u32) -> u64 {
    let at = facts.binary_search_by_key(&slot, |f| f.0);
    at.map_or(0, |n| facts[n].1)
}

/// `slot` now holds what `regs` do. Slots are 8 bytes, and a float takes two.
fn write(facts: &mut Facts, slot: u32, regs: u64, float: bool) {
    facts.retain(|f| {
        f.0 != slot && !(f.0 + 1 == slot && f.1 & FLOATS != 0) && !(float && f.0 == slot + 1)
    });
    if regs != 0 {
        let at = facts.partition_point(|f| f.0 < slot);
        facts.insert(at, (slot, regs));
    }
}

/// Follows one edit. Returns what is left of it.
fn edit(facts: &mut Facts, edit: Edit, class: RegClass) -> Option<Edit> {
    let float = class == RegClass::Float;
    let (from, to) = match edit {
        Edit::Set { to, .. } => {
            match (to.as_reg(), to.as_stack()) {
                (Some(r), _) => forget(facts, bit(r)),
                (_, Some(s)) => write(facts, s.index() as u32, 0, false),
                _ => {}
            }
            return Some(edit);
        }
        Edit::Move { from, to } => (from, to),
    };
    match (from.as_reg(), from.as_stack(), to.as_reg(), to.as_stack()) {
        (Some(r), _, _, Some(s)) => {
            let slot = s.index() as u32;
            let same = equals(facts, slot);
            if same & bit(r) != 0 {
                return None;
            }
            // Whatever equals the register equals the slot now.
            let known = bit(r) & !PASSING;
            write(facts, slot, known, float);
        }
        (_, Some(s), Some(r), _) => {
            let slot = s.index() as u32;
            let same = equals(facts, slot);
            if same & bit(r) != 0 {
                return None;
            }
            forget(facts, bit(r));
            if bit(r) & PASSING == 0 {
                match facts.binary_search_by_key(&slot, |f| f.0) {
                    Ok(n) => facts[n].1 |= bit(r),
                    Err(n) => facts.insert(n, (slot, bit(r))),
                }
            }
            let class = if float { FLOATS } else { !FLOATS };
            if same & class != 0 {
                let n = (same & class).trailing_zeros() as usize;
                let from = Allocation::reg(PReg::new(n % 32, r.class()));
                return Some(Edit::Move { from, to });
            }
        }
        (Some(from), _, Some(to), _) => {
            forget(facts, bit(to));
            if bit(to) & PASSING == 0 {
                for f in facts.iter_mut().filter(|f| f.1 & bit(from) != 0) {
                    f.1 |= bit(to);
                }
            }
        }
        (_, Some(from), _, Some(to)) => {
            let same = equals(facts, from.index() as u32);
            write(facts, to.index() as u32, same, float);
        }
        _ => {}
    }
    Some(edit)
}

/// What an instruction writes, as registers; slots it writes are forgotten here.
fn inst(m: &Machine, out: &Allocated, keeps: &Keeps, n: usize, facts: &mut Facts) {
    let at = Inst::new(n);
    let mut gone = 0;
    for (op, a) in m.inst_operands(at).iter().zip(out.of(n)) {
        if let (Some(s), OperandKind::Def) = (a.as_stack(), op.kind()) {
            write(facts, s.index() as u32, 0, op.class() == RegClass::Float);
        }
        if let (Some(r), OperandKind::Def) = (a.as_reg(), op.kind()) {
            gone |= bit(r);
        }
    }
    let kind = m.insts[n].kind;
    if matches!(kind, Kind::Call(_) | Kind::CallReg | Kind::ColdCall(..)) {
        let mut lost = !SAVED;
        if let Kind::ColdCall(..) = kind
            && let Some(keep) = keeps.get(&(n as u32))
        {
            let pairs = |bits: u32, count: u32| {
                (0..count)
                    .filter(|p| bits >> p & 1 != 0)
                    .fold(0u64, |all, p| all | 3 << (2 * p))
            };
            lost &= !(pairs(keep.ints.into(), 8) | pairs(keep.floats.into(), 16) << 32);
        }
        gone |= lost;
        // Arguments put in place before the thunk saves anything.
        if let Some(moves) = m.moves.get(m.insts[n].moves as usize) {
            gone |= moves.iter().fold(0, |all, (r, _)| all | bit(*r));
        }
    }
    if gone != 0 {
        forget(facts, gone);
    }
}

/// Removes and simplifies edits. Returns how many.
pub fn run(m: &Machine, out: &mut Allocated, keeps: &Keeps) -> usize {
    if out.num_spillslots == 0 {
        return 0;
    }
    let count = m.blocks.len();
    // Slots only hold one kind of value at a time, and a register's class says which.
    let class = |e: &Edit| match e {
        Edit::Move { from, to } => from.as_reg().or(to.as_reg()).map(|r| r.class()),
        Edit::Set { .. } => Some(RegClass::Int),
    };
    if out.edits.iter().any(|e| class(&e.1).is_none()) {
        return 0;
    }
    let mut order = Vec::with_capacity(count);
    let mut seen = vec![false; count];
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
    let first: Vec<usize> = m
        .blocks
        .iter()
        .map(|b| {
            let start = ProgPoint::before(Inst::new(b.start as usize));
            out.edits.partition_point(|e| e.0 < start)
        })
        .collect();
    let mut ends: Vec<Option<Facts>> = vec![None; count];
    let mut starts: Vec<Facts> = vec![Facts::new(); count];
    let walk = |b: usize, facts: &mut Facts, change: &mut dyn FnMut(usize, Option<Edit>)| {
        let mut next = first[b];
        let block = &m.blocks[b];
        for n in block.start as usize..block.end as usize {
            for position in [InstPosition::Before, InstPosition::After] {
                while let Some((at, e)) = out.edits.get(next)
                    && at.inst().index() == n
                    && at.pos() == position
                {
                    let class = class(e).unwrap_or(RegClass::Int);
                    change(next, edit(facts, *e, class));
                    next += 1;
                }
                if position == InstPosition::Before {
                    inst(m, out, keeps, n, facts);
                }
            }
        }
    };
    let mut settled = false;
    for _ in 0..ROUNDS {
        let mut changed = false;
        for &b in &order {
            // Assumes the most of a way in not seen yet, so only the last round counts.
            let mut start: Option<Facts> = (b == 0).then(Facts::new);
            for p in &m.blocks[b].preds {
                let Some(end) = &ends[p.index()] else {
                    continue;
                };
                match &mut start {
                    None => start = Some(end.clone()),
                    Some(facts) => facts.retain_mut(|f| {
                        f.1 &= equals(end, f.0);
                        f.1 != 0
                    }),
                }
            }
            let start = start.unwrap_or_default();
            if ends[b].is_some() && starts[b] == start {
                continue;
            }
            let mut facts = start.clone();
            starts[b] = start;
            walk(b, &mut facts, &mut |_, _| {});
            if ends[b].as_ref() != Some(&facts) {
                ends[b] = Some(facts);
                changed = true;
            }
        }
        if !changed {
            settled = true;
            break;
        }
    }
    if !settled {
        starts.iter_mut().for_each(Vec::clear);
    }
    let mut news: Vec<(usize, Option<Edit>)> = Vec::new();
    for &b in &order {
        let mut facts = std::mem::take(&mut starts[b]);
        walk(b, &mut facts, &mut |n, new| {
            let same = match (&new, &out.edits[n].1) {
                (Some(Edit::Move { from, .. }), Edit::Move { from: old, .. }) => from == old,
                (new, _) => new.is_some(),
            };
            if !same {
                news.push((n, new));
            }
        });
    }
    let changes = news.len();
    let mut gone = vec![false; out.edits.len()];
    for (n, new) in news {
        match new {
            Some(new) => out.edits[n].1 = new,
            None => gone[n] = true,
        }
    }
    let mut n = 0;
    out.edits.retain(|_| {
        n += 1;
        !gone[n - 1]
    });
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use regalloc2::SpillSlot;

    fn int(n: usize) -> Allocation {
        Allocation::reg(PReg::new(n, RegClass::Int))
    }
    fn float(n: usize) -> Allocation {
        Allocation::reg(PReg::new(n, RegClass::Float))
    }
    fn slot(n: usize) -> Allocation {
        Allocation::stack(SpillSlot::new(n))
    }
    /// What is left of a move, as its two ends.
    fn go(facts: &mut Facts, from: Allocation, to: Allocation) -> Option<(Allocation, Allocation)> {
        let class = from
            .as_reg()
            .or(to.as_reg())
            .map_or(RegClass::Int, |r| r.class());
        match edit(facts, Edit::Move { from, to }, class) {
            Some(Edit::Move { from, to }) => Some((from, to)),
            Some(Edit::Set { .. }) => panic!("a move became a constant"),
            None => None,
        }
    }

    #[test]
    fn what_a_register_still_holds() {
        let facts = &mut Facts::new();
        assert_eq!(go(facts, int(3), slot(0)), Some((int(3), slot(0))));
        // Stored already, there already, and in another register.
        assert_eq!(go(facts, int(3), slot(0)), None);
        assert_eq!(go(facts, slot(0), int(3)), None);
        assert_eq!(go(facts, slot(0), int(4)), Some((int(3), int(4))));
        // Both hold it now, so one may go.
        forget(facts, bit(PReg::new(3, RegClass::Int)));
        assert_eq!(go(facts, slot(0), int(5)), Some((int(4), int(5))));
        // A new value in the slot.
        assert_eq!(go(facts, int(9), slot(0)), Some((int(9), slot(0))));
        assert_eq!(go(facts, slot(0), int(4)), Some((int(9), int(4))));
    }

    #[test]
    fn copies_and_registers_that_pass() {
        let facts = &mut Facts::new();
        go(facts, slot(2), int(1));
        go(facts, int(1), int(2));
        assert_eq!(go(facts, int(2), slot(2)), None);
        // x16 is written without a word of it.
        go(facts, int(16), slot(4));
        assert_eq!(go(facts, slot(4), int(6)), Some((slot(4), int(6))));
        // A slot copied to another holds what the first does.
        go(facts, slot(2), slot(5));
        assert_eq!(go(facts, slot(5), int(7)), Some((int(1), int(7))));
    }

    #[test]
    fn a_float_takes_two_slots() {
        let facts = &mut Facts::new();
        go(facts, float(1), slot(2));
        assert_eq!(go(facts, slot(2), float(2)), Some((float(1), float(2))));
        // Its second slot is written.
        go(facts, int(1), slot(3));
        assert_eq!(go(facts, slot(2), float(3)), Some((slot(2), float(3))));
        // And a float over an integer's slot.
        go(facts, float(4), slot(2));
        assert_eq!(go(facts, slot(3), int(8)), Some((slot(3), int(8))));
    }
}
