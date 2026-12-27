//! Constants worth keeping in a register from block to block.
//!
//! A constant is cheaper to make again than to keep across a call, and most take one
//! instruction. But the limits every access to guest memory is compared with take two, and
//! literals need an address, and an access ends its block. So where every way into a block from
//! one that made such a constant is free of calls, the block reads the register it is in.
//! Calls on rare ways save what is in use, so they do not count.

use super::emit;
use crate::ir::*;
use std::collections::HashMap;

/// Whether `v` is a constant that takes more than one instruction.
fn costs(f: &Func, v: V) -> bool {
    let i = f.at(v);
    if i.op != Op::Const {
        return false;
    }
    let (low, high) = (i.imm as u64, f.high_bits(v));
    if i.ty.is_int() {
        let mut words = Vec::new();
        emit::integer(&mut words, 0, low);
        return words.len() > 1;
    }
    emit::small(low, high, i.ty.bits() == 128).is_none()
}

/// For each block, the constants that are in registers when it starts, with the block that made
/// each. That block dominates it: every way in carries the same maker.
pub fn plan(
    f: &Func,
    rpo: &[B],
    cold: &dyn Fn(B) -> bool,
    calls: &dyn Fn(B, u32) -> bool,
) -> Vec<HashMap<V, B>> {
    const ROUNDS: usize = 24;
    let count = f.blocks.len();
    let none = || vec![HashMap::new(); count];
    let preds = f.preds();
    let mut place = vec![NONE; count];
    for (n, &b) in rpo.iter().enumerate() {
        place[b as usize] = n as u32;
    }
    // What a block has in registers of its own at its end, and whether it lets others through.
    let mut own: Vec<Vec<V>> = vec![Vec::new(); count];
    let mut through = vec![true; count];
    for &b in rpo {
        let mut read = Vec::new();
        let mut note = |v: V| read.extend(costs(f, v).then_some(v));
        for &v in &f.blocks[b as usize].insts {
            let i = f.at(v);
            if i.op == Op::Call && calls(b, i.imm as u32) {
                through[b as usize] = false;
            }
        }
        let after = f.blocks[b as usize]
            .insts
            .iter()
            .rposition(|&v| f.at(v).op == Op::Call && calls(b, f.at(v).imm as u32))
            .map_or(0, |n| n + 1);
        for &v in &f.blocks[b as usize].insts[after..] {
            // The arguments of a call are made in their places.
            if f.at(v).op != Op::Call {
                f.for_each_use(v, &mut note);
            }
        }
        if !cold(b) {
            read.sort_unstable();
            read.dedup();
            own[b as usize] = read;
        }
    }
    // Nothing is known about a block's end until it was visited once.
    let mut starts: Vec<HashMap<V, B>> = none();
    let mut ends: Vec<Option<HashMap<V, B>>> = vec![None; count];
    for _ in 0..ROUNDS {
        let mut changed = false;
        for &b in rpo {
            let mut start: Option<HashMap<V, B>> = (b == rpo[0]).then(HashMap::new);
            for &p in &preds[b as usize] {
                if place[p as usize] == NONE {
                    continue;
                }
                let Some(end) = &ends[p as usize] else {
                    continue;
                };
                match &mut start {
                    None => start = Some(end.clone()),
                    Some(start) => start.retain(|k, maker| end.get(k) == Some(maker)),
                }
            }
            let start = start.unwrap_or_default();
            let mut end = if through[b as usize] {
                start.clone()
            } else {
                HashMap::new()
            };
            for &k in &own[b as usize] {
                end.entry(k).or_insert(b);
            }
            if ends[b as usize].as_ref() != Some(&end) {
                ends[b as usize] = Some(end);
                changed = true;
            }
            starts[b as usize] = start;
        }
        if !changed {
            for &b in rpo {
                if cold(b) || !through[b as usize] {
                    starts[b as usize] = HashMap::new();
                }
            }
            return starts;
        }
    }
    none()
}
