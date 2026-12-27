//! Control-flow facts and clean-up: dominators, block frequencies, loops, promotion of stack
//! slots to values, and inlining.

use crate::ir::*;

/// The dominator tree, over the blocks reachable from the entry.
pub struct Dom {
    pub rpo: Vec<B>,
    /// A block's place in `rpo`, `NONE` where unreachable.
    pub order: Vec<u32>,
    pub idom: Vec<B>,
    enter: Vec<u32>,
    leave: Vec<u32>,
    pub depth: Vec<u32>,
}

impl Dom {
    pub fn new(f: &Func, preds: &[Vec<B>]) -> Dom {
        let rpo = f.rpo();
        let n = f.blocks.len();
        let mut order = vec![NONE; n];
        for (i, &b) in rpo.iter().enumerate() {
            order[b as usize] = i as u32;
        }
        let mut idom = vec![NONE; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &rpo[1..] {
                let mut new = NONE;
                for &p in &preds[b as usize] {
                    if order[p as usize] == NONE || idom[p as usize] == NONE {
                        continue;
                    }
                    if new == NONE {
                        new = p;
                        continue;
                    }
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while order[x as usize] > order[y as usize] {
                            x = idom[x as usize];
                        }
                        while order[y as usize] > order[x as usize] {
                            y = idom[y as usize];
                        }
                    }
                    new = x;
                }
                if idom[b as usize] != new {
                    idom[b as usize] = new;
                    changed = true;
                }
            }
        }
        let mut children = vec![Vec::new(); n];
        for &b in rpo[1..].iter().rev() {
            children[idom[b as usize] as usize].push(b);
        }
        let (mut enter, mut leave, mut depth) = (vec![0; n], vec![0; n], vec![0; n]);
        let mut clock = 0;
        let mut stack = vec![(0 as B, 0usize)];
        while let Some((b, i)) = stack.last_mut() {
            let node = *b as usize;
            if *i == 0 {
                enter[node] = clock;
                clock += 1;
            }
            if let Some(&c) = children[node].get(*i) {
                *i += 1;
                depth[c as usize] = depth[node] + 1;
                stack.push((c, 0));
            } else {
                leave[node] = clock;
                stack.pop();
            }
        }
        Dom {
            rpo,
            order,
            idom,
            enter,
            leave,
            depth,
        }
    }
    pub fn reachable(&self, b: B) -> bool {
        self.order[b as usize] != NONE
    }
    pub fn dominates(&self, a: B, b: B) -> bool {
        self.enter[a as usize] <= self.enter[b as usize]
            && self.leave[b as usize] <= self.leave[a as usize]
    }
    /// The deepest block that dominates both.
    pub fn common(&self, mut a: B, mut b: B) -> B {
        while a != b {
            if self.depth[a as usize] < self.depth[b as usize] {
                b = self.idom[b as usize];
            } else {
                a = self.idom[a as usize];
            }
        }
        a
    }
}

/// A way taken less than this is not one the game's own code takes.
const UNLIKELY: f32 = 1.0 / 64.0;
/// The least a block counts that no unlikely way leads to.
const LEAST: f32 = 0.05;

/// How often each block runs relative to one entry, from the branch weights. A loop's body
/// counts ten times its entry.
pub fn frequencies(f: &Func, dom: &Dom) -> Vec<f32> {
    let n = f.blocks.len();
    let mut freq = vec![0f32; n];
    // Retreating edges close loops, whatever else enters them.
    let mut loop_head = vec![false; n];
    for &b in &dom.rpo {
        f.blocks[b as usize].term.for_each_edge(|e| {
            if dom.order[e.to as usize] <= dom.order[b as usize] {
                loop_head[e.to as usize] = true;
            }
        });
    }
    freq[0] = 1.0;
    // What no unlikely edge leads to is usual, however many even branches are before it.
    let mut usual = vec![false; n];
    usual[0] = true;
    // Leaving through a call marked cold makes the whole block rare.
    let rare = |b: B| {
        f.blocks[b as usize].insts.iter().any(|&v| {
            let i = f.at(v);
            i.op == Op::Call && f.calls[i.imm as usize].cold
        })
    };
    for &b in &dom.rpo {
        if loop_head[b as usize] {
            freq[b as usize] *= 10.0;
        }
        if usual[b as usize] {
            freq[b as usize] = freq[b as usize].max(LEAST);
        }
        let here = freq[b as usize];
        let block = &f.blocks[b as usize];
        let on = usual[b as usize];
        let mut give = |to: B, share: f32, likely: bool| {
            if dom.order[to as usize] > dom.order[b as usize] {
                freq[to as usize] += here * share;
                usual[to as usize] |= on && likely;
            }
        };
        match &block.term {
            Term::If(_, a, c, w) => {
                let mut share = f32::from(*w) / 4096.0;
                if *w == EVEN {
                    match (rare(a.to), rare(c.to)) {
                        (true, false) => share = 1.0 / 4096.0,
                        (false, true) => share = 4095.0 / 4096.0,
                        _ => {}
                    }
                }
                give(a.to, share, share > UNLIKELY);
                give(c.to, 1.0 - share, 1.0 - share > UNLIKELY);
            }
            Term::Switch(_, d, cases) => {
                let share = 1.0 / (cases.len() + 1) as f32;
                give(d.to, share, true);
                for (_, e) in cases {
                    give(e.to, share, true);
                }
            }
            term => term.for_each_edge(|e| give(e.to, 1.0, true)),
        }
    }
    freq
}

/// Turns the stack slots that only whole loads and stores of one type touch into values.
pub fn promote(f: &mut Func) {
    let count = f.slots.len();
    if count == 0 {
        return;
    }
    // Slot addresses, by value.
    let mut slot_of: Vec<u32> = vec![NONE; f.insts.len()];
    let mut ty = vec![Ty::Void; count];
    let mut whole = vec![true; count];
    for block in &f.blocks {
        for &v in &block.insts {
            if f.at(v).op == Op::SlotAddr {
                slot_of[v as usize] = f.at(v).imm as u32;
            }
        }
    }
    let slot = |v: V| slot_of[v as usize];
    {
        let mut touch = |s: u32, t: Ty| {
            if s != NONE {
                let s = s as usize;
                if ty[s] == Ty::Void {
                    ty[s] = t;
                }
                whole[s] &= ty[s] == t;
            }
        };
        let mut lost = Vec::new();
        for (b, block) in f.blocks.iter().enumerate() {
            for &v in &block.insts {
                let i = f.at(v);
                match i.op {
                    Op::Load => touch(slot(i.args[0]), i.ty),
                    Op::Store => {
                        touch(slot(i.args[0]), i.ty);
                        lost.push(slot(i.args[1]));
                    }
                    _ => f.for_each_use(v, |a| lost.push(slot(a))),
                }
            }
            f.for_each_term_use(b as B, |a| lost.push(slot(a)));
        }
        for s in lost {
            if s != NONE {
                whole[s as usize] = false;
            }
        }
    }
    let vars: Vec<usize> = (0..count)
        .filter(|&s| whole[s] && ty[s] != Ty::Void)
        .collect();
    let mut var_of = vec![NONE; count];
    for (i, &s) in vars.iter().enumerate() {
        var_of[s] = i as u32;
    }
    let var = |v: V| match slot(v) {
        NONE => NONE,
        s => var_of[s as usize],
    };
    let n = f.blocks.len();
    let words = vars.len().div_ceil(64).max(1);
    let preds = f.preds();
    let dom = Dom::new(f, &preds);
    // Liveness of the variables, to place only the parameters something reads.
    let mut uses = vec![0u64; n * words];
    let mut defs = vec![0u64; n * words];
    for &b in &dom.rpo {
        let at = b as usize * words;
        for &v in &f.blocks[b as usize].insts {
            let i = f.at(v);
            if !matches!(i.op, Op::Load | Op::Store) {
                continue;
            }
            let x = var(i.args[0]);
            if x == NONE {
                continue;
            }
            let (w, bit) = (at + x as usize / 64, 1u64 << (x % 64));
            if i.op == Op::Load {
                if defs[w] & bit == 0 {
                    uses[w] |= bit;
                }
            } else {
                defs[w] |= bit;
            }
        }
    }
    let mut live = uses.clone();
    let mut changed = true;
    while changed {
        changed = false;
        for &b in dom.rpo.iter().rev() {
            for w in 0..words {
                let mut out = 0;
                f.blocks[b as usize]
                    .term
                    .for_each_edge(|e| out |= live[e.to as usize * words + w]);
                let at = b as usize * words + w;
                let new = uses[at] | (out & !defs[at]);
                if new != live[at] {
                    live[at] = new;
                    changed = true;
                }
            }
        }
    }
    // Dominance frontiers, then parameters at the iterated frontier of each definition.
    let mut frontier: Vec<Vec<B>> = vec![Vec::new(); n];
    for &b in &dom.rpo {
        if preds[b as usize].len() < 2 {
            continue;
        }
        for &p in &preds[b as usize] {
            if !dom.reachable(p) {
                continue;
            }
            let mut r = p;
            while r != dom.idom[b as usize] {
                if frontier[r as usize].last() != Some(&b) {
                    frontier[r as usize].push(b);
                }
                r = dom.idom[r as usize];
            }
        }
    }
    let mut params: Vec<Vec<(u32, V)>> = vec![Vec::new(); n];
    let mut placed = vec![NONE; n];
    let mut work = Vec::new();
    for x in 0..vars.len() {
        let (w, bit) = (x / 64, 1u64 << (x % 64));
        work.clear();
        for &b in &dom.rpo {
            if defs[b as usize * words + w] & bit != 0 {
                work.push(b);
            }
        }
        while let Some(b) = work.pop() {
            for &d in &frontier[b as usize] {
                if placed[d as usize] != x as u32 && live[d as usize * words + w] & bit != 0 {
                    placed[d as usize] = x as u32;
                    let v = f.push(Inst::new(Op::Param, ty[vars[x]], &[], 0));
                    params[d as usize].push((x as u32, v));
                    work.push(d);
                }
            }
        }
    }
    // Rename down the dominator tree.
    let mut children = vec![Vec::new(); n];
    for &b in &dom.rpo[1..] {
        children[dom.idom[b as usize] as usize].push(b);
    }
    let undefs: Vec<V> = vars.iter().map(|&s| f.undef(ty[s])).collect();
    let mut current = undefs;
    let mut replace: Map<V, V> = Map::default();
    let mut stack: Vec<(B, bool)> = vec![(0, false)];
    let mut undo: Vec<Vec<(u32, V)>> = Vec::new();
    while let Some((b, done)) = stack.pop() {
        if done {
            for (x, old) in undo.pop().unwrap_or_default().into_iter().rev() {
                current[x as usize] = old;
            }
            continue;
        }
        let mut saved = Vec::new();
        for &(x, v) in &params[b as usize] {
            saved.push((x, current[x as usize]));
            current[x as usize] = v;
        }
        let insts = std::mem::take(&mut f.blocks[b as usize].insts);
        let mut kept = Vec::with_capacity(insts.len());
        for v in insts {
            let i = f.at(v);
            let x = match i.op {
                Op::Load | Op::Store => var(i.args[0]),
                Op::SlotAddr if var(v) != NONE => continue,
                _ => NONE,
            };
            if x == NONE {
                kept.push(v);
            } else if i.op == Op::Load {
                replace.insert(v, current[x as usize]);
            } else {
                let value = i.args[1];
                saved.push((x, current[x as usize]));
                current[x as usize] = value;
            }
        }
        f.blocks[b as usize].insts = kept;
        let mut term = std::mem::replace(&mut f.blocks[b as usize].term, Term::Unreachable);
        for edge in term.edges_mut() {
            for &(x, _) in &params[edge.to as usize] {
                edge.args.push(current[x as usize]);
            }
        }
        f.blocks[b as usize].term = term;
        undo.push(saved);
        stack.push((b, true));
        for &c in children[b as usize].iter().rev() {
            stack.push((c, false));
        }
    }
    for (b, list) in params.into_iter().enumerate() {
        for (_, v) in list {
            f.insts[v as usize].imm = f.blocks[b].params.len() as i64;
            f.blocks[b].params.push(v);
        }
    }
    let resolve = |mut v: V| {
        while let Some(&to) = replace.get(&v) {
            v = to;
        }
        v
    };
    rewrite(f, resolve);
}

/// Applies `resolve` to every value a reachable instruction or terminator reads.
pub fn rewrite(f: &mut Func, resolve: impl Fn(V) -> V) {
    for b in 0..f.blocks.len() {
        for i in 0..f.blocks[b].insts.len() {
            let v = f.blocks[b].insts[i];
            let inst = &mut f.insts[v as usize];
            if inst.op == Op::Call {
                let call = inst.imm as usize;
                rewrite_call(&mut f.calls[call], &resolve);
            } else {
                let count = inst.arg_count();
                for a in &mut inst.args[..count] {
                    *a = resolve(*a);
                }
            }
        }
        rewrite_term(f, b, &resolve);
    }
}

pub fn rewrite_call(call: &mut CallInfo, resolve: &impl Fn(V) -> V) {
    if let Callee::Value(v) = &mut call.callee {
        *v = resolve(*v);
    }
    for a in &mut call.args {
        *a = resolve(*a);
    }
}

pub fn rewrite_term(f: &mut Func, b: usize, resolve: &impl Fn(V) -> V) {
    let term = &mut f.blocks[b].term;
    match term {
        Term::If(v, ..) | Term::Switch(v, ..) => *v = resolve(*v),
        Term::Ret(v) if *v != NONE => *v = resolve(*v),
        Term::Tail(call) => rewrite_call(&mut f.calls[*call as usize], resolve),
        _ => {}
    }
    for edge in term.edges_mut() {
        for a in &mut edge.args {
            *a = resolve(*a);
        }
    }
}

/// Copies the callees `find` knows into `f` in place of their calls.
pub fn inline<'a>(f: &mut Func, find: impl Fn(Sym) -> Option<&'a Func>) {
    let mut b = 0;
    // Blocks an earlier step appended are copies or tails; tails are visited in turn.
    while b < f.blocks.len() {
        let mut i = 0;
        while i < f.blocks[b].insts.len() {
            let v = f.blocks[b].insts[i];
            let inst = *f.at(v);
            let callee = match inst.op {
                Op::Call => match f.calls[inst.imm as usize].callee {
                    Callee::Sym(s) => find(s),
                    Callee::Value(_) => None,
                },
                _ => None,
            };
            let Some(callee) = callee else {
                i += 1;
                continue;
            };
            let args = std::mem::take(&mut f.calls[inst.imm as usize].args);
            i += splice(f, b, i, v, callee, &args);
        }
        // A tail call to an inlined leaf returns what the leaf does.
        if let Term::Tail(call) = f.blocks[b].term
            && let Callee::Sym(s) = f.calls[call as usize].callee
            && let Some(callee) = find(s)
        {
            let args = std::mem::take(&mut f.calls[call as usize].args);
            let v = f.push(Inst::new(Op::Call, callee.ret, &[], i64::from(call)));
            let at = f.blocks[b].insts.len();
            f.blocks[b].insts.push(v);
            f.blocks[b].term = Term::Ret(v);
            splice(f, b, at, v, callee, &args);
        }
        b += 1;
    }
}

/// Replaces the call `v`, instruction `i` of block `b`, with `callee`'s body. Returns how many
/// instructions of `b` to step over.
fn splice(f: &mut Func, b: usize, i: usize, v: V, callee: &Func, args: &[V]) -> usize {
    let base = f.insts.len() as V;
    let slots = f.slots.len() as i64;
    let calls = f.calls.len() as i64;
    let blocks = f.blocks.len() as B;
    let single = callee.blocks.len() == 1 && matches!(callee.blocks[0].term, Term::Ret(_));
    let map = |a: V| if a == NONE { NONE } else { a + base };
    for inst in &callee.insts {
        let mut inst = *inst;
        match inst.op {
            Op::SlotAddr => inst.imm += slots,
            Op::Call => inst.imm += calls,
            Op::Const => {}
            _ => {
                let count = inst.arg_count();
                for a in &mut inst.args[..count] {
                    *a = map(*a);
                }
            }
        }
        f.insts.push(inst);
    }
    f.slots.extend(&callee.slots);
    for call in &callee.calls {
        let mut call = call.clone();
        rewrite_call(&mut call, &map);
        f.calls.push(call);
    }
    // The arguments: each parameter becomes a copy of the value passed.
    for (&p, &a) in callee.blocks[0].params.iter().zip(args) {
        f.insts[map(p) as usize] = Inst::new(Op::Bitcast, callee.ty(p), &[a], 0);
    }
    let params = || callee.blocks[0].params.iter().map(|&p| map(p));
    if single {
        let block = &callee.blocks[0];
        let body: Vec<V> = params()
            .chain(block.insts.iter().map(|&x| map(x)))
            .collect();
        if let Term::Ret(r) = block.term
            && r != NONE
        {
            f.insts[v as usize] = Inst::new(Op::Bitcast, callee.ret, &[map(r)], 0);
        } else {
            f.insts[v as usize] = Inst::new(Op::Undef, Ty::I32, &[], 0);
        }
        let count = body.len();
        f.blocks[b].insts.splice(i..i, body);
        return count + 1;
    }
    let tail_insts = f.blocks[b].insts.split_off(i + 1);
    f.blocks[b].insts.pop();
    let tail = blocks + callee.blocks.len() as B;
    let first: Vec<V> = params().collect();
    f.blocks[b].insts.extend(first);
    let old = std::mem::replace(
        &mut f.blocks[b].term,
        Term::Jump(Edge {
            to: blocks,
            args: Vec::new(),
        }),
    );
    for (index, block) in callee.blocks.iter().enumerate() {
        let mut term = block.term.clone();
        match &mut term {
            Term::If(c, ..) | Term::Switch(c, ..) => *c = map(*c),
            Term::Ret(r) => {
                term = Term::Jump(Edge {
                    to: tail,
                    args: if *r == NONE {
                        Vec::new()
                    } else {
                        vec![map(*r)]
                    },
                });
            }
            Term::Tail(call) => *call += calls as u32,
            _ => {}
        }
        if !matches!(&term, Term::Jump(e) if e.to == tail) {
            for edge in term.edges_mut() {
                edge.to += blocks;
                for a in &mut edge.args {
                    *a = map(*a);
                }
            }
        }
        f.blocks.push(Block {
            params: if index == 0 {
                Vec::new()
            } else {
                block.params.iter().map(|&p| map(p)).collect()
            },
            insts: block.insts.iter().map(|&x| map(x)).collect(),
            term,
        });
    }
    let mut params = Vec::new();
    if callee.ret != Ty::Void {
        f.insts[v as usize] = Inst::new(Op::Param, callee.ret, &[], 0);
        params.push(v);
    }
    f.blocks.push(Block {
        params,
        insts: tail_insts,
        term: old,
    });
    0
}

/// Removes empty jumps, joins straight lines, folds decided branches and drops parameters
/// whose sources agree. Returns whether anything changed.
pub fn tidy(f: &mut Func) -> bool {
    let mut any = false;
    // Decided branches.
    for b in 0..f.blocks.len() {
        let new = match &f.blocks[b].term {
            Term::If(v, yes, no, _) => match f.as_const(*v) {
                Some(c) => Some(if c & 1 != 0 { yes.clone() } else { no.clone() }),
                None if yes.to == no.to && yes.args == no.args => Some(yes.clone()),
                None if f.at(*v).op == Op::Undef => Some(no.clone()),
                None => None,
            },
            Term::Switch(v, default, cases) => f.as_const(*v).map(|c| {
                cases
                    .iter()
                    .find(|&&(n, _)| n == c)
                    .map_or(default, |(_, e)| e)
                    .clone()
            }),
            _ => None,
        };
        if let Some(edge) = new {
            f.blocks[b].term = Term::Jump(edge);
            any = true;
        }
    }
    // A switch with one case is a comparison; with two, a pair of them.
    for b in 0..f.blocks.len() {
        if let Term::Switch(v, default, cases) = &f.blocks[b].term
            && cases.len() <= 2
        {
            let (v, default, mut cases) = (*v, default.clone(), cases.clone());
            let ty = f.ty(v);
            any = true;
            let Some((n, e)) = cases.pop() else {
                f.blocks[b].term = Term::Jump(default);
                continue;
            };
            let k = f.iconst(ty, n);
            let test = f.push(Inst::new(Op::Icmp(Cc::Eq), Ty::I1, &[v, k], 0));
            let rest = if cases.is_empty() {
                default
            } else {
                f.blocks.push(Block {
                    params: Vec::new(),
                    insts: Vec::new(),
                    term: Term::Switch(v, default, cases),
                });
                Edge {
                    to: f.blocks.len() as B - 1,
                    args: Vec::new(),
                }
            };
            f.blocks[b].insts.push(test);
            f.blocks[b].term = Term::If(test, e, rest, EVEN);
        }
    }
    // Skip blocks that only jump on, where their parameters serve nothing else.
    let mut hop: Vec<Option<Edge>> = vec![None; f.blocks.len()];
    for (b, block) in f.blocks.iter().enumerate().skip(1) {
        if block.insts.is_empty()
            && let Term::Jump(e) = &block.term
            && e.to as usize != b
            && block.params.is_empty()
        {
            hop[b] = Some(e.clone());
        }
    }
    for b in 0..f.blocks.len() {
        let mut term = std::mem::replace(&mut f.blocks[b].term, Term::Unreachable);
        for edge in term.edges_mut() {
            for _ in 0..8 {
                let Some(next) = &hop[edge.to as usize] else {
                    break;
                };
                *edge = next.clone();
                any = true;
            }
        }
        f.blocks[b].term = term;
    }
    let mut preds = vec![0u32; f.blocks.len()];
    let rpo = f.rpo();
    let mut reachable = vec![false; f.blocks.len()];
    for &b in &rpo {
        reachable[b as usize] = true;
        f.blocks[b as usize]
            .term
            .for_each_edge(|e| preds[e.to as usize] += 1);
    }
    for (b, seen) in reachable.iter().enumerate() {
        if !seen {
            f.blocks[b] = Block::default();
        }
    }
    let mut replace: Map<V, V> = Map::default();
    // Join a block to its only predecessor.
    for &b in &rpo {
        while let Term::Jump(e) = &f.blocks[b as usize].term {
            let to = e.to;
            if to == b || to == 0 || preds[to as usize] != 1 {
                break;
            }
            let args = e.args.clone();
            let next = std::mem::take(&mut f.blocks[to as usize]);
            for (p, a) in next.params.into_iter().zip(args) {
                replace.insert(p, a);
            }
            f.blocks[b as usize].insts.extend(next.insts);
            f.blocks[b as usize].term = next.term;
            preds[to as usize] = 0;
            any = true;
        }
    }
    if !replace.is_empty() {
        rewrite(f, |mut v| {
            while let Some(&to) = replace.get(&v) {
                v = to;
            }
            v
        });
    }
    any | prune_params(f)
}

/// Drops block parameters that always carry one value, and those nothing reads.
pub fn prune_params(f: &mut Func) -> bool {
    let preds = f.preds();
    let dom = Dom::new(f, &preds);
    let rpo = dom.rpo.clone();
    let mut any = false;
    let mut home = vec![0 as B; f.insts.len()];
    for &b in &rpo {
        let block = &f.blocks[b as usize];
        for &v in block.params.iter().chain(&block.insts) {
            home[v as usize] = b;
        }
    }
    loop {
        // The one value each parameter receives: NONE for none yet, itself for several.
        let mut source: Vec<Vec<V>> = f
            .blocks
            .iter()
            .map(|b| vec![NONE; b.params.len()])
            .collect();
        for &b in &rpo {
            f.blocks[b as usize].term.for_each_edge(|e| {
                let params = &f.blocks[e.to as usize].params;
                for ((s, &a), &p) in source[e.to as usize].iter_mut().zip(&e.args).zip(params) {
                    if a == p || *s == p || f.at(a).op == Op::Undef {
                        continue;
                    }
                    if *s == NONE {
                        *s = a;
                    } else if *s != a {
                        *s = p;
                    }
                }
            });
        }
        let used = used_values(f, &rpo);
        let mut replace: Map<V, V> = Map::default();
        let mut keep: Vec<Option<Vec<bool>>> = vec![None; f.blocks.len()];
        for &b in &rpo[1..] {
            let block = &f.blocks[b as usize];
            let mut mask = vec![true; block.params.len()];
            for (i, &p) in block.params.iter().enumerate() {
                let s = source[b as usize][i];
                if !used[p as usize] {
                    mask[i] = false;
                } else if s != p
                    // An undefined source was passed over, so `s` may not reach here.
                    && (s == NONE
                        || home.get(s as usize).is_none_or(|&h| dom.dominates(h, b)))
                {
                    mask[i] = false;
                    replace.insert(p, s);
                }
            }
            if mask.contains(&false) {
                keep[b as usize] = Some(mask);
            }
        }
        if keep.iter().all(Option::is_none) {
            return any;
        }
        any = true;
        for s in replace.values_mut() {
            if *s == NONE {
                *s = f.push(Inst::new(Op::Undef, Ty::I32, &[], 0));
            }
        }
        let fix: Vec<(V, V)> = replace.iter().map(|(&p, &s)| (p, s)).collect();
        for (p, s) in fix {
            if f.at(s).op == Op::Undef {
                let ty = f.ty(p);
                let u = f.undef(ty);
                replace.insert(p, u);
            }
        }
        for b in 0..f.blocks.len() {
            let mut term = std::mem::replace(&mut f.blocks[b].term, Term::Unreachable);
            for edge in term.edges_mut() {
                if let Some(mask) = &keep[edge.to as usize] {
                    let mut i = 0;
                    edge.args.retain(|_| {
                        i += 1;
                        mask[i - 1]
                    });
                }
            }
            f.blocks[b].term = term;
            if let Some(mask) = &keep[b] {
                let mut i = 0;
                f.blocks[b].params.retain(|_| {
                    i += 1;
                    mask[i - 1]
                });
            }
        }
        rewrite(f, |mut v| {
            let mut left = 64;
            while let Some(&to) = replace.get(&v) {
                v = to;
                left -= 1;
                if left == 0 {
                    break;
                }
            }
            v
        });
    }
}

/// Which values something with an effect needs, through the pure instructions and the
/// parameters between.
pub fn used_values(f: &Func, rpo: &[B]) -> Vec<bool> {
    let mut used = vec![false; f.insts.len()];
    let mut work: Vec<V> = Vec::new();
    // Where each parameter's values come from.
    let mut incoming: Map<V, Vec<V>> = Map::default();
    let mark = |v: V, used: &mut Vec<bool>, work: &mut Vec<V>| {
        if !used[v as usize] {
            used[v as usize] = true;
            work.push(v);
        }
    };
    for &b in rpo {
        let block = &f.blocks[b as usize];
        for &v in &block.insts {
            if matches!(f.at(v).op, Op::Store | Op::Call) {
                mark(v, &mut used, &mut work);
            }
        }
        if let Some(v) = block.term.input() {
            mark(v, &mut used, &mut work);
        }
        if let Term::Tail(call) = block.term {
            f.for_each_call_use(call, |v| mark(v, &mut used, &mut work));
        }
        block.term.for_each_edge(|e| {
            for (&p, &a) in f.blocks[e.to as usize].params.iter().zip(&e.args) {
                incoming.entry(p).or_default().push(a);
            }
        });
    }
    while let Some(v) = work.pop() {
        if f.at(v).op == Op::Param {
            if let Some(from) = incoming.get(&v) {
                for &a in from {
                    mark(a, &mut used, &mut work);
                }
            }
        } else {
            f.for_each_use(v, |a| mark(a, &mut used, &mut work));
        }
    }
    used
}

/// Drops instructions whose results nothing needs.
pub fn sweep(f: &mut Func) {
    let rpo = f.rpo();
    let used = used_values(f, &rpo);
    for block in &mut f.blocks {
        block.insts.retain(|&v| used[v as usize]);
    }
}
