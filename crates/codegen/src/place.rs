//! Decides which block each pure instruction runs in: as late as its readers allow, out of
//! loops, and copied into rare blocks when only those read it. Then orders every block.

use crate::cfg::{self, Dom};
use crate::ir::*;

#[derive(Clone, Copy)]
enum Site {
    Inst(V),
    Term(B),
}

/// A block this much rarer than another counts as cold next to it.
const RARE: f32 = 1.0 / 16.0;

/// Places the instructions and returns each block's frequency.
pub fn place(f: &mut Func) -> Vec<f32> {
    let preds = f.preds();
    let dom = Dom::new(f, &preds);
    let freq = cfg::frequencies(f, &dom);
    let rpo = dom.rpo.clone();
    let mut home = vec![0 as B; f.insts.len()];
    let mut sites: Vec<Vec<Site>> = vec![Vec::new(); f.insts.len()];
    for &b in &rpo {
        let block = &f.blocks[b as usize];
        for &v in block.params.iter().chain(&block.insts) {
            home[v as usize] = b;
        }
        for &v in &block.insts {
            f.for_each_use(v, |a| sites[a as usize].push(Site::Inst(v)));
        }
        f.for_each_term_use(b, |a| sites[a as usize].push(Site::Term(b)));
    }
    let mut hoisted = std::collections::HashMap::new();
    for &b in rpo.iter().rev() {
        let insts = f.blocks[b as usize].insts.clone();
        for &v in insts.iter().rev() {
            let inst = *f.at(v);
            if !inst.pure() {
                continue;
            }
            let at = |s: &Site, home: &[B]| match *s {
                Site::Inst(u) => home[u as usize],
                Site::Term(b) => b,
            };
            let mut target = NONE;
            let mut blocks: Vec<B> = Vec::new();
            // One instruction on a value that is around anyway may be made many times.
            let cheap = matches!(inst.op, Op::SymAddr | Op::SlotAddr)
                || (matches!(inst.op, Op::Add | Op::Sub | Op::And)
                    && f.at(inst.args[1]).op == Op::Const);
            let limit = if cheap { 48 } else { 8 };
            for s in &sites[v as usize] {
                let u = at(s, &home);
                target = if target == NONE {
                    u
                } else {
                    dom.common(target, u)
                };
                if blocks.len() <= limit && !blocks.contains(&u) {
                    blocks.push(u);
                }
            }
            if target == NONE {
                continue;
            }
            // Out of loops, but no higher than its operands.
            let mut early = 0;
            for &a in inst.args() {
                let h = home[a as usize];
                if dom.depth[h as usize] > dom.depth[early as usize] {
                    early = h;
                }
            }
            let mut best = target;
            let mut up = target;
            while up != early && dom.depth[up as usize] > dom.depth[early as usize] {
                up = dom.idom[up as usize];
                if freq[up as usize] < freq[best as usize] * 0.5 {
                    best = up;
                }
            }
            // Registers are worth more than one instruction in a loop, but for a few.
            let mut crowded = false;
            // What takes two instructions gains nothing over a reload.
            let one = matches!(inst.op, Op::Add | Op::Sub) && {
                let n = f.at(inst.args[1]).imm as i32;
                let n = n.unsigned_abs();
                n < 4096 || n & 0xfff == 0 && n < 1 << 24
            };
            if cheap && one && best != target {
                let count = hoisted.entry(best).or_insert(0u32);
                *count += 1;
                if *count > 3 {
                    best = target;
                    crowded = true;
                }
            }
            // Only rare readers below a common block that is not: a copy for each. Also for what
            // costs less to make than to store and reload, if that runs no more often or the
            // loop has too many of them.
            let here = freq[target as usize];
            if blocks.len() > 1
                && blocks.len() <= limit
                && !matches!(inst.op, Op::Udiv | Op::Sdiv | Op::Fdiv)
                && (cheap
                    && (crowded || blocks.iter().map(|&u| freq[u as usize]).sum::<f32>() <= here)
                    || blocks.iter().all(|&u| freq[u as usize] < here * RARE))
            {
                let list = std::mem::take(&mut sites[v as usize]);
                for (n, &block) in blocks.iter().enumerate() {
                    let copy = if n == 0 {
                        v
                    } else {
                        let copy = f.push(inst);
                        home.push(block);
                        sites.push(Vec::new());
                        for &a in &inst.args[..inst.arg_count()] {
                            sites[a as usize].push(Site::Inst(copy));
                        }
                        copy
                    };
                    home[copy as usize] = block;
                    for s in &list {
                        if at(s, &home) != block {
                            continue;
                        }
                        sites[copy as usize].push(*s);
                        if copy == v {
                            continue;
                        }
                        let swap = |a: V| if a == v { copy } else { a };
                        match *s {
                            Site::Inst(u) => {
                                let user = &mut f.insts[u as usize];
                                if user.op == Op::Call {
                                    let call = user.imm as usize;
                                    cfg::rewrite_call(&mut f.calls[call], &swap);
                                } else {
                                    let count = user.arg_count();
                                    for a in &mut user.args[..count] {
                                        *a = swap(*a);
                                    }
                                }
                            }
                            Site::Term(b) => cfg::rewrite_term(f, b as usize, &swap),
                        }
                    }
                }
                continue;
            }
            home[v as usize] = best;
        }
    }
    order(f, &rpo, &home);
    freq
}

/// Lists each block's instructions: those with effects in their old order, the rest just
/// before their first reader.
fn order(f: &mut Func, rpo: &[B], home: &[B]) {
    let mut done = vec![false; f.insts.len()];
    for &b in rpo {
        let old = std::mem::take(&mut f.blocks[b as usize].insts);
        let mut new = Vec::with_capacity(old.len());
        let mut stack: Vec<(V, bool)> = Vec::new();
        let mut roots: Vec<V> = Vec::new();
        let mut list = |f: &Func, roots: &mut Vec<V>, new: &mut Vec<V>| {
            for v in roots.drain(..).rev() {
                stack.push((v, false));
            }
            while let Some((v, ready)) = stack.pop() {
                let i = f.at(v);
                if done[v as usize]
                    || !i.pure()
                    || matches!(i.op, Op::Const)
                    || home[v as usize] != b
                {
                    continue;
                }
                if ready {
                    done[v as usize] = true;
                    new.push(v);
                } else {
                    stack.push((v, true));
                    for &a in i.args().iter().rev() {
                        stack.push((a, false));
                    }
                }
            }
        };
        for v in old {
            if f.at(v).pure() {
                continue;
            }
            f.for_each_use(v, |a| roots.push(a));
            list(f, &mut roots, &mut new);
            new.push(v);
        }
        f.for_each_term_use(b, |a| roots.push(a));
        list(f, &mut roots, &mut new);
        // Read only in later blocks.
        f.blocks[b as usize].insts = new;
    }
    // Values placed here for blocks further on: list them at the end, in operand order.
    let mut late: Vec<Vec<V>> = vec![Vec::new(); f.blocks.len()];
    let mut need: Vec<V> = Vec::new();
    for &b in rpo {
        for i in 0..f.blocks[b as usize].insts.len() {
            let v = f.blocks[b as usize].insts[i];
            f.for_each_use(v, |a| need.push(a));
        }
        f.for_each_term_use(b, |a| need.push(a));
    }
    let mut stack: Vec<(V, bool)> = need.into_iter().map(|v| (v, false)).collect();
    while let Some((v, ready)) = stack.pop() {
        let i = f.at(v);
        if done[v as usize] || !i.pure() || i.op == Op::Const {
            continue;
        }
        if ready {
            done[v as usize] = true;
            late[home[v as usize] as usize].push(v);
        } else {
            stack.push((v, true));
            for &a in i.args() {
                stack.push((a, false));
            }
        }
    }
    for (b, list) in late.into_iter().enumerate() {
        f.blocks[b].insts.extend(list);
    }
}
