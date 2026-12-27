//! Loops that the full tier writes as one Wasm loop (spec 05 §10.3), planned before they
//! are emitted. A branch tests the values its comparison read, and a condition result that
//! nothing reads is not computed.
//!
//! Turning short forward branches into selects made these loops slower: the host guesses
//! most of them, and the selects form one long dependency chain.
use super::{residency::int_masks, *};

/// A comparison whose operands are still in their registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Test {
    pub field: u8,
    pub a: Value,
    pub b: Value,
    pub signed: bool,
}

#[derive(Debug, Default)]
pub(super) struct LoopPlan {
    /// Each block up to its closing branch, without the condition results nothing reads.
    pub bodies: Vec<Vec<Instruction>>,
    /// What each block's closing branch tests.
    pub tests: Vec<Option<Test>>,
    /// The comparison in the last block that only the loop's exits have to make.
    pub deferred: Option<Test>,
}

const ALL: u8 = u8::MAX;

/// The closing branch of `block` and the instructions before it.
pub(super) fn split(block: &RegionBlock) -> (&[Instruction], Option<Branch>) {
    match block.insns.split_last() {
        Some((last, body)) if matches!(last.op, Op::Branch(_)) => {
            let Op::Branch(branch) = last.op else {
                unreachable!()
            };
            (body, Some(branch))
        }
        _ => (&block.insns, None),
    }
}

/// The comparison `op` writes to a condition field.
fn comparison(op: &Op) -> Option<Test> {
    let (field, a, b, signed) = match *op {
        Op::Compare {
            field,
            a,
            b,
            signed,
        } => (field, a, b, signed),
        Op::Assign(Assign {
            dst, record: true, ..
        })
        | Op::Rotate {
            dst, record: true, ..
        } => (0, Value::Reg(dst), Value::Imm(0), true),
        _ => return None,
    };
    (a != Value::Carry && b != Value::Carry).then_some(Test {
        field,
        a,
        b,
        signed,
    })
}

/// The condition fields `op` reads, and those it writes whatever they held. Leaving the loop
/// publishes the condition register, so an instruction that may leave reads all of it.
fn fields(op: &Op) -> (u8, u8) {
    match *op {
        Op::Assign(Assign { record, .. }) | Op::Rotate { record, .. } => (0, u8::from(record)),
        Op::Compare { field, .. } => (0, 1 << field),
        Op::CrField { dst, src } => (1 << src, 1 << dst),
        Op::Noop { supervisor: false } => (0, 0),
        _ => (ALL, 0),
    }
}

/// Follow `tests`, the comparison each condition field holds, through `ops`.
fn follow(tests: &mut [Option<Test>; 8], ops: &[Instruction]) {
    for ins in ops {
        let written = int_masks(ins).1;
        let uses = |value: Value| matches!(value, Value::Reg(r) if written & (1 << r) != 0);
        for test in tests.iter_mut() {
            *test = test.filter(|test| !uses(test.a) && !uses(test.b));
        }
        match ins.op {
            Op::Assign(Assign { record, .. }) | Op::Rotate { record, .. } if record => {
                tests[0] = comparison(&ins.op);
            }
            Op::Compare { field, .. } => tests[usize::from(field)] = comparison(&ins.op),
            Op::Assign(_) | Op::Rotate { .. } | Op::Noop { .. } | Op::Memory(_) => {}
            _ => *tests = [None; 8],
        }
    }
}

/// Plan the loop `blocks[head..=latch]`, whose only backward branch is the last one. Every
/// other branch goes forward, and `uses_block_body` holds for each block.
pub(super) fn plan_loop(blocks: &[RegionBlock], head: usize, latch: usize) -> LoopPlan {
    let body = &blocks[head..=latch];
    let n = body.len();
    let inner = |target: Option<u8>| {
        target
            .map(|t| usize::from(t).wrapping_sub(head))
            .filter(|&t| t < n)
    };
    let conditional = |branch: Branch| branch.options & 20 != 20;

    let mut plan = LoopPlan::default();
    let mut arriving: Vec<Option<[Option<Test>; 8]>> = vec![None; n];
    arriving[0] = Some([None; 8]);
    for (j, block) in body.iter().enumerate() {
        let (ops, branch) = split(block);
        let mut held = arriving[j].unwrap_or([None; 8]);
        follow(&mut held, ops);
        plan.tests.push(branch.and_then(|branch| {
            (branch.options & 20 == 4 && branch.condition & 3 != 3)
                .then(|| held[usize::from(branch.condition >> 2)])
                .flatten()
        }));
        for next in [inner(block.fallthrough_target), inner(block.branch_target)]
            .into_iter()
            .flatten()
            .filter(|&next| next > j)
        {
            let known = arriving[next].get_or_insert(held);
            for (known, held) in known.iter_mut().zip(held) {
                *known = known.filter(|&test| held == Some(test));
            }
        }
    }

    // Condition fields read later, back to front.
    let mut live = vec![ALL; n];
    let mut dead: Vec<Vec<bool>> = body.iter().map(|b| vec![false; b.insns.len()]).collect();
    for j in (0..n).rev() {
        let (ops, branch) = split(&body[j]);
        let mut out = if j + 1 == n { ALL } else { 0 };
        if j + 1 < n {
            let falls = branch.is_none_or(conditional);
            let targets = [
                falls.then_some(body[j].fallthrough_target),
                branch.map(|_| body[j].branch_target),
            ];
            for target in targets.into_iter().flatten() {
                out |= inner(target).filter(|&t| t > j).map_or(ALL, |t| live[t]);
            }
        }
        if let Some(branch) = branch
            && branch.options & 16 == 0
            && plan.tests[j].is_none()
        {
            out |= 1 << (branch.condition >> 2);
        }
        for (i, ins) in ops.iter().enumerate().rev() {
            let (read, written) = fields(&ins.op);
            dead[j][i] = written != 0 && written & out == 0;
            out = out & !written | read;
        }
        live[j] = out;
    }
    if let Some(test) = plan.tests[n - 1]
        && live[0] & (1 << test.field) == 0
    {
        let (ops, _) = split(&body[n - 1]);
        let made = ops
            .iter()
            .rposition(|ins| fields(&ins.op).1 & (1 << test.field) != 0);
        if let Some(made) = made
            && comparison(&ops[made].op) == Some(test)
            && ops[made + 1..]
                .iter()
                .all(|ins| fields(&ins.op).0 & (1 << test.field) == 0)
        {
            dead[n - 1][made] = true;
            plan.deferred = Some(test);
        }
    }
    for (block, dead) in body.iter().zip(&dead) {
        let ops = split(block).0.iter().zip(dead).map(|(ins, &dead)| {
            let mut ins = ins.clone();
            if dead {
                match &mut ins.op {
                    Op::Assign(Assign { record, .. }) | Op::Rotate { record, .. } => {
                        *record = false;
                    }
                    op => *op = Op::Noop { supervisor: false },
                }
            }
            ins
        });
        plan.bodies.push(ops.collect());
    }

    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Blocks from words and their branch and fallthrough targets.
    fn blocks(parts: &[(&[u32], Option<u8>, Option<u8>)]) -> Vec<RegionBlock> {
        let mut offset = 0;
        let mut blocks = Vec::new();
        for &(words, branch_target, fallthrough_target) in parts {
            blocks.push(RegionBlock {
                split_branch: false,
                split_fallthrough: false,
                offset,
                insns: words
                    .iter()
                    .map(|&word| Instruction {
                        op: alchemii_ppc::lower(word),
                        word,
                    })
                    .collect(),
                fast: true,
                branch_target,
                fallthrough_target,
            });
            offset += 4 * words.len() as u32;
        }
        blocks
    }

    const CMPW_3_4: u32 = 0x7c03_2000;
    const CMPWI_7_0: u32 = 0x2c07_0000;
    const ADDI_3: u32 = 0x3863_0001;
    const ADDI_5: u32 = 0x38a5_0001;
    const SRWI_7: u32 = 0x54e7_f87e;
    const LWZ_6: u32 = 0x80c8_0000;
    const BGT: u32 = 0x4181_0008;
    const BNE: u32 = 0x4082_fff0;

    #[test]
    fn a_result_that_nothing_reads_is_not_computed() {
        let body = blocks(&[
            (&[CMPW_3_4, ADDI_5, BGT], Some(2), Some(1)),
            (&[ADDI_5], None, Some(2)),
            (&[SRWI_7, CMPWI_7_0, BNE], Some(0), Some(3)),
        ]);
        let plan = plan_loop(&body, 0, 2);
        assert_eq!(
            plan.tests[0],
            Some(Test {
                field: 0,
                a: Value::Reg(3),
                b: Value::Reg(4),
                signed: true
            })
        );
        assert_eq!(plan.bodies[0][0].op, Op::Noop { supervisor: false });
        // The exits still make the last comparison.
        assert_eq!(plan.deferred, plan.tests[2]);
        assert_eq!(plan.bodies[2][1].op, Op::Noop { supervisor: false });
    }

    #[test]
    fn a_changed_operand_or_a_way_out_keeps_the_result() {
        // The branch can no longer test r3.
        let changed = blocks(&[
            (&[CMPW_3_4, ADDI_3, BGT], Some(2), Some(1)),
            (&[ADDI_5], None, Some(2)),
            (&[SRWI_7, CMPWI_7_0, BNE], Some(0), Some(3)),
        ]);
        let plan = plan_loop(&changed, 0, 2);
        assert_eq!(plan.tests[0], None);
        assert_eq!(plan.bodies[0][0].op, changed[0].insns[0].op);
        // The load may leave the loop, which publishes the condition register. It also sees
        // the last comparison of the iteration before, unless the first block makes its own.
        let leaves = blocks(&[
            (&[CMPW_3_4, ADDI_5, BGT], Some(2), Some(1)),
            (&[LWZ_6], None, Some(2)),
            (&[SRWI_7, CMPWI_7_0, BNE], Some(0), Some(3)),
        ]);
        let plan = plan_loop(&leaves, 0, 2);
        assert!(plan.tests[0].is_some());
        assert_eq!(plan.bodies[0][0].op, leaves[0].insns[0].op);
        assert_eq!(plan.deferred, plan.tests[2]);
        let early = blocks(&[
            (&[LWZ_6, CMPW_3_4, BGT], Some(2), Some(1)),
            (&[ADDI_5], None, Some(2)),
            (&[SRWI_7, CMPWI_7_0, BNE], Some(0), Some(3)),
        ]);
        assert_eq!(plan_loop(&early, 0, 2).deferred, None);
    }
}
