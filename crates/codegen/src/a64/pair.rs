//! Joins loads and stores of neighbouring words into one instruction, moving one of them
//! past what cannot tell.

use super::inst::*;
use crate::ir::Mem;
use regalloc2::Operand;

type Chosen = (MInst, Vec<Operand>);

/// How far apart two halves may be.
const WINDOW: usize = 24;

/// The pair form of a scaled load or store, and its size.
fn form(word: u32) -> Option<(u32, i32)> {
    Some(match word >> 22 {
        0x2e4 => (0x2900_0000, 4),
        0x2e5 => (0x2940_0000, 4),
        0x3e4 => (0xa900_0000, 8),
        0x3e5 => (0xa940_0000, 8),
        0x2f4 => (0x2d00_0000, 4),
        0x2f5 => (0x2d40_0000, 4),
        0x3f4 => (0x6d00_0000, 8),
        0x3f5 => (0x6d40_0000, 8),
        0x0f6 => (0xad00_0000, 16),
        0x0f7 => (0xad40_0000, 16),
        _ => return None,
    })
}

fn base(c: &Chosen) -> Option<regalloc2::VReg> {
    c.1.last().map(|o| o.vreg())
}

/// Whether both may touch the same bytes. `size` is of the one that moves.
fn touches(
    a: (Mem, i32, Option<regalloc2::VReg>),
    size: i32,
    other: &Chosen,
    writes: bool,
) -> bool {
    let apart = |mem: Mem| a.0 != mem && a.0 != Mem::Any && mem != Mem::Any;
    match other.0.access {
        Access::None => false,
        Access::All => true,
        Access::Load(..) | Access::LoadAt(_) if !writes => false,
        Access::LoadAt(mem) | Access::StoreAt(mem) => !apart(mem),
        Access::Load(mem, n) | Access::Store(mem, n) => {
            if apart(mem) {
                return false;
            }
            // No access is wider than 16 bytes.
            !(base(other) == a.2 && (n + 16 <= a.1 || a.1 + size <= n))
        }
    }
}

pub fn pair(mut list: Vec<Chosen>) -> Vec<Chosen> {
    let mut gone = vec![false; list.len()];
    for i in 0..list.len() {
        if gone[i] || list[i].0.kind != Kind::Word {
            continue;
        }
        let (load, mem, offset) = match list[i].0.access {
            Access::Load(mem, n) => (true, mem, n),
            Access::Store(mem, n) => (false, mem, n),
            _ => continue,
        };
        let Some((word, size)) = form(list[i].0.word) else {
            continue;
        };
        let at = base(&list[i]);
        let mut found = None;
        for j in i + 1..list.len().min(i + 1 + WINDOW) {
            if gone[j] {
                continue;
            }
            let same = list[j].0.kind == Kind::Word
                && list[j].0.word >> 22 == list[i].0.word >> 22
                && base(&list[j]) == at;
            let other = match list[j].0.access {
                Access::Load(_, n) | Access::Store(_, n) => Some(n),
                _ => None,
            };
            if same
                && let Some(n) = other
                && (n - offset).abs() == size
                && (-64 * size..64 * size).contains(&n.min(offset))
                && n.min(offset) % size == 0
            {
                found = Some((j, n));
                break;
            }
            // The first store moves down past this one.
            if !load && touches((mem, offset, at), size, &list[j], true) {
                break;
            }
        }
        let Some((j, n)) = found else { continue };
        if load {
            // The second load moves up: nothing between may write what it reads.
            let clear =
                (i + 1..j).all(|k| gone[k] || !touches((mem, n, at), size, &list[k], false));
            // Nor define its base, which the first load reads too.
            if !clear {
                continue;
            }
        }
        let (keep, drop) = if load { (i, j) } else { (j, i) };
        gone[drop] = true;
        let (low, high) = if offset < n { (i, j) } else { (j, i) };
        let value = |c: &Chosen| (c.1.len() == 2).then(|| c.1[0]);
        let mut inst = plain_pair(word | (((n.min(offset) / size) & 0x7f) as u32) << 15);
        let mut operands = Vec::with_capacity(3);
        for (which, bit) in [(low, 0), (high, 10)] {
            match value(&list[which]) {
                Some(o) => {
                    inst.at[operands.len()] = bit;
                    operands.push(o);
                }
                None => inst.word |= 31 << bit,
            }
        }
        inst.at[operands.len()] = 5;
        operands.extend(list[i].1.last().copied());
        inst.access = if load {
            Access::LoadAt(mem)
        } else {
            Access::StoreAt(mem)
        };
        list[keep] = (inst, operands);
    }
    let mut n = 0;
    list.retain(|_| {
        n += 1;
        !gone[n - 1]
    });
    list
}

fn plain_pair(word: u32) -> MInst {
    super::isel::plain(Kind::Word, word)
}
