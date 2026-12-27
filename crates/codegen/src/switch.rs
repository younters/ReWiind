//! Turns switches into branches, leaving only those a jump table suits, and branches on
//! conditions the flags cannot hold at once into several.

use crate::ir::*;

/// Fewer cases than this are compared one by one.
const TABLE: usize = 5;

pub fn lower(f: &mut Func) {
    for b in 0..f.blocks.len() {
        if !matches!(f.blocks[b].term, Term::Switch(..)) {
            continue;
        }
        let Term::Switch(v, default, mut cases) =
            std::mem::replace(&mut f.blocks[b].term, Term::Unreachable)
        else {
            continue;
        };
        cases.sort_by_key(|c| c.0);
        split(f, b, v, default, cases);
    }
    conditions(f);
}

/// One run of compares makes `a or (b and c)`, but not `(a and b) or (c and d)`: a branch on
/// that becomes two.
fn conditions(f: &mut Func) {
    let mut readers = vec![0u32; f.insts.len()];
    for b in 0..f.blocks.len() {
        for &v in &f.blocks[b].insts {
            f.for_each_use(v, |a| readers[a as usize] += 1);
        }
        f.for_each_term_use(b as B, |a| readers[a as usize] += 1);
    }
    let mut b = 0;
    while b < f.blocks.len() {
        if let Term::If(c, ..) = f.blocks[b].term
            && let op @ (Op::Or | Op::And) = f.at(c).op
            && readers.get(c as usize) == Some(&1)
        {
            let (mut nested, mut simple) = (Vec::new(), Vec::new());
            let mut todo = vec![c];
            while let Some(v) = todo.pop() {
                let i = f.at(v);
                let once = v == c || readers[v as usize] == 1;
                if once && i.op == op {
                    todo.extend([i.args[1], i.args[0]]);
                } else if matches!(i.op, Op::AllOf | Op::AnyOf)
                    || once && matches!(i.op, Op::Or | Op::And)
                {
                    nested.push(v);
                } else {
                    simple.push(v);
                }
            }
            if nested.len() > 1 {
                divide(f, b, op, nested, simple);
            }
        }
        b += 1;
    }
}

/// Gives each of the `nested` conditions its own branch, the first with the `simple` ones.
fn divide(f: &mut Func, b: usize, op: Op, nested: Vec<V>, simple: Vec<V>) {
    let Term::If(_, yes, no, weight) = std::mem::replace(&mut f.blocks[b].term, Term::Unreachable)
    else {
        return;
    };
    let count = nested.len() as u32;
    // How often each branch goes on to the next.
    let part = if op == Op::Or {
        EVEN.min(weight / count as Weight)
    } else {
        4096 - (4096 - weight.min(4096)) / count as Weight
    };
    let mut at = b;
    for (n, &v) in nested.iter().enumerate() {
        let mut c = v;
        for &s in simple.iter().filter(|_| n == 0) {
            c = f.push(Inst::new(op, Ty::I1, &[c, s], 0));
            f.blocks[at].insts.push(c);
        }
        let last = n + 1 == nested.len();
        let next = f.blocks.len();
        let on = Edge {
            to: next as B,
            args: Vec::new(),
        };
        let (yes, no) = match op {
            _ if last => (yes.clone(), no.clone()),
            Op::Or => (yes.clone(), on),
            _ => (on, no.clone()),
        };
        f.blocks[at].term = Term::If(c, yes, no, part);
        if !last {
            f.blocks.push(Block::default());
            at = next;
        }
    }
}

fn split(f: &mut Func, b: usize, v: V, default: Edge, mut cases: Vec<(u64, Edge)>) {
    let ty = f.ty(v);
    let span = match (cases.first(), cases.last()) {
        (Some(a), Some(z)) => z.0 - a.0,
        _ => {
            f.blocks[b].term = Term::Jump(default);
            return;
        }
    };
    if cases.len() >= TABLE && span < 4000 && span <= 3 * cases.len() as u64 + 8 {
        f.blocks[b].term = Term::Switch(v, default, cases);
        return;
    }
    let test = |f: &mut Func, cc: Cc, n: u64| {
        let n = f.iconst(ty, n);
        let c = f.push(Inst::new(Op::Icmp(cc), Ty::I1, &[v, n], 0));
        f.blocks[b].insts.push(c);
        c
    };
    let block = |f: &mut Func| {
        f.blocks.push(Block::default());
        f.blocks.len() - 1
    };
    let to = |b: usize| Edge {
        to: b as B,
        args: Vec::new(),
    };
    if cases.len() < TABLE {
        let (n, edge) = cases.remove(0);
        let c = test(f, Cc::Eq, n);
        if cases.is_empty() {
            f.blocks[b].term = Term::If(c, edge, default, EVEN);
            return;
        }
        let rest = block(f);
        f.blocks[b].term = Term::If(c, edge, to(rest), EVEN);
        split(f, rest, v, default, cases);
        return;
    }
    let high = cases.split_off(cases.len() / 2);
    let c = test(f, Cc::Ult, high[0].0);
    let (l, h) = (block(f), block(f));
    f.blocks[b].term = Term::If(c, to(l), to(h), EVEN);
    split(f, l, v, default.clone(), cases);
    split(f, h, v, default, high);
}
