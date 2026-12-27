//! What stage 4 knows about a compiled region before printing it (spec 05 sections 2 and 5):
//! which guest registers live in locals, which flag results are dead, which blocks are
//! open-coded, and which loops the machine may skip.

pub(super) mod pointers;
pub(super) mod registers;
pub(super) mod singles;

use crate::lift::{CompiledRegion, Instruction, RegionBlock};
use alchemii_ppc::{Cache, FloatOp, Op, Special, Target, Transfer, TransferKind, Value};

// Plain supervisor-only accesses on both runtime profiles (runtime/src/registers.rs).
pub(super) fn plain_spr_read(spr: u16) -> bool {
    matches!(spr, 18 | 19 | 26 | 27 | 272..=275 | 912..=921 | 1008 | 1017)
}

pub(super) fn plain_spr_write_mask(spr: u16) -> Option<u32> {
    match spr {
        26 | 27 | 272..=275 => Some(u32::MAX),
        912..=919 => Some(0x3f07_3f07),
        _ => None,
    }
}

pub(super) fn is_plain_special(op: &Op) -> bool {
    match *op {
        Op::Special {
            special: Special::Msr,
            write: false,
            ..
        } => true,
        Op::Special {
            special: Special::Spr(spr),
            write,
            ..
        } => {
            if write {
                plain_spr_write_mask(spr).is_some()
            } else {
                plain_spr_read(spr)
            }
        }
        _ => false,
    }
}

pub(super) fn uses_block_body(block: &RegionBlock) -> bool {
    block.fast
        || matches!(
            block.insns.as_slice(),
            [Instruction {
                op: Op::Cache {
                    kind: Cache::Touch,
                    ..
                },
                ..
            }]
        )
        || matches!(block.insns.as_slice(), [ins] if is_plain_special(&ins.op))
}

/// These singleton blocks can run inline when their address and timing checks pass.
pub(super) fn inline_cache(block: &RegionBlock) -> Option<(Cache, alchemii_ppc::Address)> {
    match block.insns.as_slice() {
        [
            Instruction {
                op:
                    Op::Cache {
                        kind: kind @ (Cache::Probe | Cache::InvalidateData | Cache::Zero),
                        address,
                    },
                ..
            },
        ] => Some((*kind, *address)),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct RegionLocals {
    pub gpr_used: u32,
    pub gpr_written: u32,
    pub cr_used: bool,
    pub cr_written: bool,
    pub lr_used: bool,
    pub lr_written: bool,
    pub ctr_used: bool,
    pub ctr_written: bool,
    pub xer_used: bool,
    pub xer_written: bool,
    pub needs_reload: bool,
    pub has_direct_call: bool,
    pub has_blr: bool,
    pub has_memory: bool,
    /// A multiple-register transfer, which direct Play runs as a memory group.
    pub has_multiple: bool,
}

impl RegionLocals {
    pub fn analyze(region: &CompiledRegion) -> Self {
        let mut l = Self::default();
        let mut touch_gpr = |reg: u8, write: bool| {
            l.gpr_used |= 1 << reg;
            if write {
                l.gpr_written |= 1 << reg;
            }
        };
        let mut lmw_mask = 0u32;
        for block in &region.blocks {
            if let Some((kind, address)) = inline_cache(block) {
                l.has_memory |= kind == Cache::Zero;
                if let Some(base) = address.base {
                    touch_gpr(base, false);
                }
                if let Value::Reg(r) = address.offset {
                    touch_gpr(r, false);
                }
            }
            if !uses_block_body(block) {
                if block.fallthrough_target.is_some() {
                    l.needs_reload = true;
                }
                continue;
            }
            for ins in &block.insns {
                match ins.op {
                    Op::Assign(assign) => {
                        if let Value::Reg(r) = assign.a {
                            touch_gpr(r, false);
                        } else if matches!(assign.a, Value::Carry) {
                            l.xer_used = true;
                        }
                        if let Value::Reg(r) = assign.b {
                            touch_gpr(r, false);
                        } else if matches!(assign.b, Value::Carry) {
                            l.xer_used = true;
                        }
                        touch_gpr(assign.dst, true);
                        if assign.carry_in {
                            l.xer_used = true;
                        }
                        if assign.carry_out || assign.overflow {
                            l.xer_used = true;
                            l.xer_written = true;
                        }
                        if assign.record {
                            l.cr_used = true;
                            l.cr_written = true;
                            l.xer_used = true;
                        }
                    }
                    Op::Compare { a, b, .. } => {
                        if let Value::Reg(r) = a {
                            touch_gpr(r, false);
                        } else if matches!(a, Value::Carry) {
                            l.xer_used = true;
                        }
                        if let Value::Reg(r) = b {
                            touch_gpr(r, false);
                        } else if matches!(b, Value::Carry) {
                            l.xer_used = true;
                        }
                        l.cr_used = true;
                        l.cr_written = true;
                        l.xer_used = true;
                    }
                    Op::Rotate {
                        dst,
                        src,
                        shift,
                        record,
                        ..
                    } => {
                        touch_gpr(src, false);
                        if let Value::Reg(r) = shift {
                            touch_gpr(r, false);
                        } else if matches!(shift, Value::Carry) {
                            l.xer_used = true;
                        }
                        touch_gpr(dst, true);
                        if record {
                            l.cr_used = true;
                            l.cr_written = true;
                            l.xer_used = true;
                        }
                    }
                    Op::CrBit { .. } | Op::CrField { .. } => {
                        l.cr_used = true;
                        l.cr_written = true;
                    }
                    Op::Special {
                        reg,
                        special,
                        write,
                    } => match special {
                        Special::Spr(1) => {
                            touch_gpr(reg, !write);
                            l.xer_used = true;
                            if write {
                                l.xer_written = true;
                            }
                        }
                        Special::Spr(8) => {
                            touch_gpr(reg, !write);
                            l.lr_used = true;
                            if write {
                                l.lr_written = true;
                            }
                        }
                        Special::Spr(9) => {
                            touch_gpr(reg, !write);
                            l.ctr_used = true;
                            if write {
                                l.ctr_written = true;
                            }
                        }
                        Special::Cr => {
                            touch_gpr(reg, true);
                            l.cr_used = true;
                        }
                        Special::CrMask(_) => {
                            touch_gpr(reg, false);
                            l.cr_used = true;
                            l.cr_written = true;
                        }
                        Special::XerToCr(_) => {
                            l.cr_used = true;
                            l.cr_written = true;
                            l.xer_used = true;
                            l.xer_written = true;
                        }
                        Special::Spr(268 | 269) if !write => touch_gpr(reg, true),
                        Special::Msr => touch_gpr(reg, !write),
                        Special::Spr(spr)
                            if (!write && plain_spr_read(spr))
                                || (write && plain_spr_write_mask(spr).is_some()) =>
                        {
                            touch_gpr(reg, !write)
                        }
                        _ => {}
                    },
                    Op::Memory(op) => {
                        if scalar_width(op.kind).is_some()
                            || matches!(op.kind, TransferKind::Quantized { .. })
                        {
                            l.has_memory = true;
                        }
                        if let Some(base) = op.address.base {
                            touch_gpr(base, op.update);
                        }
                        if let Value::Reg(r) = op.address.offset {
                            touch_gpr(r, false);
                        }
                        match op.kind {
                            TransferKind::Multiple => {
                                l.has_multiple = true;
                                if !op.store {
                                    for r in op.register..32 {
                                        lmw_mask |= 1 << r;
                                    }
                                }
                            }
                            TransferKind::Quantized { .. }
                            | TransferKind::Float(_)
                            | TransferKind::FloatInteger => {}
                            _ => touch_gpr(op.register, !op.store),
                        }
                    }
                    Op::Float(op) => {
                        if op.record
                            || matches!(op.op, FloatOp::Compare { .. } | FloatOp::MoveStatusField)
                        {
                            l.cr_used = true;
                            l.cr_written = true;
                        }
                    }
                    Op::Branch(branch) => {
                        if matches!(branch.target, Target::Link) {
                            l.lr_used = true;
                        }
                        if branch.link {
                            l.lr_used = true;
                            l.lr_written = true;
                        }
                        if matches!(branch.target, Target::Count) {
                            l.ctr_used = true;
                        }
                        if branch.options & 4 == 0 {
                            l.ctr_used = true;
                            l.ctr_written = true;
                        }
                        if branch.options & 16 == 0 {
                            l.cr_used = true;
                        }
                        if branch.link && !matches!(branch.target, Target::Relative(4)) {
                            l.has_direct_call = true;
                            if block.fallthrough_target.is_some() {
                                l.needs_reload = true;
                            }
                        } else if !branch.link && matches!(branch.target, Target::Link) {
                            l.has_blr = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        // Any GPR local also loaded by lmw must be mutable so we can reload it after lmw.
        l.gpr_written |= l.gpr_used & lmw_mask;
        l
    }
}

/// Registers whose local may differ from `machine.cpu` (bits 0-31 GPRs, then CR, LR, CTR,
/// XER), as far as one instruction can make them.
pub(super) const DIRTY_CR: u64 = 1 << 32;
pub(super) const DIRTY_LR: u64 = 1 << 33;
pub(super) const DIRTY_CTR: u64 = 1 << 34;
pub(super) const DIRTY_XER: u64 = 1 << 35;

/// A run of infallible instructions with the CR0 and CA results that a later instruction of
/// the run overwrites before any read removed (spec 05 section 2, flags).
pub(super) fn segment_ops(ops: &[Instruction]) -> Vec<Op> {
    let mut output = Vec::with_capacity(ops.len());
    let mut cr0_live = true;
    let mut ca_live = true;
    for ins in ops.iter().rev() {
        let mut op = ins.op.clone();
        match &mut op {
            Op::Assign(assign) => {
                let reads_ca = assign.carry_in
                    || matches!(assign.a, Value::Carry)
                    || matches!(assign.b, Value::Carry);
                if assign.record {
                    assign.record = cr0_live;
                    cr0_live = false;
                }
                if assign.carry_out {
                    assign.carry_out = ca_live;
                    ca_live = false;
                }
                ca_live |= reads_ca;
            }
            Op::Rotate { shift, record, .. } => {
                if *record {
                    *record = cr0_live;
                    cr0_live = false;
                }
                ca_live |= matches!(shift, Value::Carry);
            }
            Op::Compare { field: 0, a, b, .. } => {
                if !cr0_live {
                    op = Op::Noop { supervisor: false };
                } else {
                    ca_live |= matches!(a, Value::Carry) || matches!(b, Value::Carry);
                }
                cr0_live = false;
            }
            Op::Compare { a, b, .. } => {
                ca_live |= matches!(a, Value::Carry) || matches!(b, Value::Carry);
            }
            Op::CrBit { a, b, .. } => cr0_live |= *a < 4 || *b < 4,
            Op::CrField { dst, src } => cr0_live = *src == 0 || (*dst != 0 && cr0_live),
            Op::Special { special, write, .. } => match special {
                Special::Cr => cr0_live = true,
                Special::CrMask(mask) if *mask & 0x80 != 0 => cr0_live = false,
                Special::XerToCr(field) => {
                    cr0_live &= *field != 0;
                    ca_live = true;
                }
                Special::Spr(1) => ca_live = !*write,
                _ => {}
            },
            _ => {}
        }
        output.push(op);
    }
    output.reverse();
    output
}

/// A loop the machine may skip exactly (spec 05 section 5).
pub(super) enum Idle {
    /// A loop with no reads and stable register outputs after the first iteration.
    Spin,
    /// Load, compare, branch back: nothing changes while the loaded value does not.
    Poll { load: Transfer, size: u8 },
}

pub(super) fn idle_shape(ops: &[Instruction]) -> Option<Idle> {
    let Op::Branch(branch) = ops.last()?.op else {
        return None;
    };
    if branch.link || branch.options & 4 == 0 {
        return None;
    }
    let Target::Relative(offset) = branch.target else {
        return None;
    };
    if (offset == 0 && ops.len() == 1) || fast_idle_loop(ops).is_some_and(|loads| loads.is_empty())
    {
        return Some(Idle::Spin);
    }
    let [load, compare, _] = ops else { return None };
    if offset != -8 || !matches!(compare.op, Op::Compare { .. }) {
        return None;
    }
    let Op::Memory(load) = load.op else {
        return None;
    };
    let TransferKind::Unsigned(size) = load.kind else {
        return None;
    };
    if !matches!(size, 1 | 2 | 4)
        || load.store
        || load.update
        || load.address.base == Some(load.register)
        || load.address.offset == Value::Reg(load.register)
    {
        return None;
    }
    Some(Idle::Poll { load, size })
}

/// Identify one straight-line period whose outputs repeat when its loads are unchanged.
/// Returns the load instruction indices and byte widths in execution order.
pub(super) fn fast_idle_loop(ops: &[Instruction]) -> Option<Vec<(usize, u8)>> {
    let (tail, body) = ops.split_last()?;
    if ops.len() > 32 {
        return None;
    }
    let Op::Branch(branch) = tail.op else {
        return None;
    };
    if branch.link
        || branch.options & 4 == 0
        || branch.target != Target::Relative(-4 * body.len() as i32)
    {
        return None;
    }

    stable_poll_body(body.iter(), false)
}

/// The call and return affect only LR and PC. Certify the remaining instructions
/// in execution order, including the production and consumption of carry.
pub(super) struct WordCopyLoop {
    pub source: u8,
    pub destination: u8,
    pub data: u8,
    pub stride: i32,
}

pub(super) fn word_copy_loop(block: &RegionBlock, index: usize) -> Option<WordCopyLoop> {
    let [load, store, branch] = block.insns.as_slice() else {
        return None;
    };
    if block.branch_target != Some(index as u8) || branch.word != 0x4200_fff8 {
        return None;
    }
    let (Op::Memory(load), Op::Memory(store)) = (&load.op, &store.op) else {
        return None;
    };
    let (source, destination) = (load.address.base?, store.address.base?);
    let Value::Imm(stride) = load.address.offset else {
        return None;
    };
    if load.store
        || !store.store
        || !load.update
        || !store.update
        || load.kind != TransferKind::Unsigned(4)
        || store.kind != load.kind
        || store.address.offset != Value::Imm(stride)
        || !matches!(stride as i32, -4 | 4)
        || source == destination
        || load.register != store.register
        || load.register == source
        || load.register == destination
    {
        return None;
    }
    Some(WordCopyLoop {
        source,
        destination,
        data: load.register,
        stride: stride as i32,
    })
}

/// Small leaf bodies whose only effects are integer register writes and return.
pub(super) fn inline_integer_leaf(region: &CompiledRegion) -> Option<&[Instruction]> {
    let [block] = region.blocks.as_slice() else {
        return None;
    };
    let (return_insn, body) = block.insns.split_last()?;
    (block.fast
        && return_insn.word == 0x4e80_0020
        && (1..=6).contains(&body.len())
        && body.iter().all(|insn| {
            matches!(
                insn.op,
                Op::Assign(_)
                    | Op::Compare { .. }
                    | Op::Rotate { .. }
                    | Op::CrBit { .. }
                    | Op::CrField { .. }
                    | Op::Noop { supervisor: false }
            )
        }))
    .then_some(body)
}

pub(super) fn leaf_wait(leaf: &RegionBlock, tail: &RegionBlock) -> bool {
    let Some((ret, leaf_body)) = leaf.insns.split_last() else {
        return false;
    };
    let Some((back, tail_body)) = tail.insns.split_last() else {
        return false;
    };
    leaf.fast
        && tail.fast
        && 1 + leaf.insns.len() + tail.insns.len() <= 32
        && matches!(ret.op, Op::Branch(b)
            if !b.link && b.options & 20 == 20 && b.target == Target::Link)
        && matches!(back.op, Op::Branch(b)
            if !b.link && b.options & 4 != 0
                && b.target == Target::Relative(-4 * tail.insns.len() as i32))
        && stable_poll_body(leaf_body.iter().chain(tail_body), true)
            .is_some_and(|loads| !loads.is_empty())
}

fn stable_poll_body<'a>(
    body: impl Iterator<Item = &'a Instruction> + Clone,
    allow_carry: bool,
) -> Option<Vec<(usize, u8)>> {
    let gpr_bit = |reg: u8| 1u32 << reg;
    let value_bit = |value| match value {
        Value::Reg(reg) => gpr_bit(reg),
        _ => 0,
    };
    let cr_field = |field: u8| 0xf000_0000u32 >> (field * 4);
    let mut changed_gpr = 0;
    let mut changed_cr = 0;
    let mut changed_carry = false;
    for ins in body.clone() {
        match ins.op {
            _ if ins.word == 0x6000_0000 => {} // ori r0,r0,0
            Op::Assign(assign) => {
                changed_gpr |= gpr_bit(assign.dst);
                changed_carry |= assign.carry_out;
                if assign.record {
                    changed_cr |= cr_field(0);
                }
            }
            Op::Rotate { dst, record, .. } => {
                changed_gpr |= gpr_bit(dst);
                if record {
                    changed_cr |= cr_field(0);
                }
            }
            Op::Memory(load) => changed_gpr |= gpr_bit(load.register),
            Op::Compare { field, .. } | Op::CrField { dst: field, .. } => {
                changed_cr |= cr_field(field);
            }
            Op::CrBit { dst, .. } => changed_cr |= 1 << (31 - dst),
            _ => {}
        }
    }
    let mut defined_gpr = !changed_gpr;
    let mut defined_cr = !changed_cr;
    let mut defined_carry = !changed_carry;
    let mut loads = Vec::new();
    for (index, ins) in body.enumerate() {
        let (gpr_read, gpr_write, cr_read, cr_write) = match ins.op {
            _ if ins.word == 0x6000_0000 => continue,
            Op::Noop { supervisor: false } => continue,
            Op::Memory(load) if !load.store && !load.update => {
                if load.address.offset == Value::Carry && !defined_carry {
                    return None;
                }
                let width = match load.kind {
                    TransferKind::Unsigned(width @ (1 | 2 | 4))
                    | TransferKind::Reverse(width @ (2 | 4)) => width,
                    TransferKind::SignedHalf => 2,
                    _ => return None,
                };
                let address = load.address.base.map_or(0, gpr_bit) | value_bit(load.address.offset);
                loads.push((index, width));
                (address, gpr_bit(load.register), 0, 0)
            }
            Op::Assign(assign)
                if (allow_carry || (!assign.carry_in && !assign.carry_out))
                    && !assign.overflow
                    && !matches!(
                        assign.op,
                        alchemii_ppc::Alu::Div | alchemii_ppc::Alu::DivUnsigned
                    ) =>
            {
                if (assign.carry_in || assign.a == Value::Carry || assign.b == Value::Carry)
                    && !defined_carry
                {
                    return None;
                }
                defined_carry |= assign.carry_out;
                (
                    value_bit(assign.a) | value_bit(assign.b),
                    gpr_bit(assign.dst),
                    0,
                    if assign.record { cr_field(0) } else { 0 },
                )
            }
            Op::Rotate {
                dst,
                src,
                shift,
                insert,
                record,
                ..
            } => {
                if shift == Value::Carry && !defined_carry {
                    return None;
                }
                (
                    gpr_bit(src) | value_bit(shift) | if insert { gpr_bit(dst) } else { 0 },
                    gpr_bit(dst),
                    0,
                    if record { cr_field(0) } else { 0 },
                )
            }
            Op::Compare { field, a, b, .. } => {
                if (a == Value::Carry || b == Value::Carry) && !defined_carry {
                    return None;
                }
                (value_bit(a) | value_bit(b), 0, 0, cr_field(field))
            }
            Op::CrField { dst, src } => (0, 0, cr_field(src), cr_field(dst)),
            Op::CrBit { dst, a, b, .. } => {
                (0, 0, (1 << (31 - a)) | (1 << (31 - b)), 1 << (31 - dst))
            }
            _ => return None,
        };
        if gpr_read & !defined_gpr != 0 || cr_read & !defined_cr != 0 {
            return None;
        }
        defined_gpr |= gpr_write;
        defined_cr |= cr_write;
    }
    Some(loads)
}

/// Match adjacent D-form word loads. The result says whether the first load
/// addresses the lower word.
pub(super) fn word_load_pair(first: Transfer, second: Transfer) -> Option<bool> {
    if [first, second]
        .iter()
        .any(|op| op.store || op.update || op.kind != TransferKind::Unsigned(4))
        || first.address.base != second.address.base
        || first.address.base == Some(first.register)
    {
        return None;
    }
    let (Value::Imm(a), Value::Imm(b)) = (first.address.offset, second.address.offset) else {
        return None;
    };
    match (b as i32).checked_sub(a as i32)? {
        4 => Some(true),
        -4 => Some(false),
        _ => None,
    }
}

pub(super) fn scalar_width(kind: TransferKind) -> Option<u8> {
    match kind {
        TransferKind::Unsigned(width)
        | TransferKind::Reverse(width)
        | TransferKind::Float(width) => Some(width),
        TransferKind::SignedHalf => Some(2),
        TransferKind::FloatInteger => Some(4),
        _ => None,
    }
}

pub(super) fn can_exit_for_device_access(op: Transfer) -> bool {
    if op.store {
        op.kind != TransferKind::Multiple
    } else {
        scalar_width(op.kind).is_some_and(|width| width <= 4)
    }
}

pub(super) fn overwrites_fp_flags(op: FloatOp) -> bool {
    matches!(
        op,
        FloatOp::Add
            | FloatOp::Sub
            | FloatOp::Mul
            | FloatOp::Div
            | FloatOp::Madd
            | FloatOp::Msub
            | FloatOp::Nmadd
            | FloatOp::Nmsub
            | FloatOp::Round
            | FloatOp::Sum(0 | 1)
            | FloatOp::MulScalar(0 | 1)
            | FloatOp::MaddScalar(0 | 1)
    )
}

// Some(false) means a later arithmetic op kills the flags. Some(true) means
// that paired-single availability must also be established before deferring them.
pub(super) fn fp_flag_kills(ops: &[Instruction]) -> Vec<Option<bool>> {
    let mut kills = vec![None; ops.len()];
    let mut next = None;
    for (ins, kill) in ops.iter().zip(&mut kills).rev() {
        match ins.op {
            Op::Float(op) if !op.record && overwrites_fp_flags(op.op) => {
                *kill = next;
                next = Some(op.precision == alchemii_ppc::Precision::Pair);
            }
            Op::Float(op)
                if !op.record
                    && matches!(
                        op.op,
                        FloatOp::Move
                            | FloatOp::Abs
                            | FloatOp::Neg
                            | FloatOp::Nabs
                            | FloatOp::Select
                            | FloatOp::Merge(..)
                    ) =>
            {
                next = next.map(|pair| pair || op.precision == alchemii_ppc::Precision::Pair);
            }
            Op::Noop { supervisor: false }
            | Op::Assign(_)
            | Op::Compare { .. }
            | Op::Rotate { .. }
            | Op::CrBit { .. }
            | Op::CrField { .. } => {}
            _ => next = None,
        }
    }
    kills
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(opcode: u32, reg: u32, base: u32, imm: u32) -> u32 {
        opcode << 26 | reg << 21 | base << 16 | imm
    }

    #[test]
    fn defers_fp_flags_only_until_a_guaranteed_overwrite() {
        use alchemii_ppc::{Float, Precision};

        let fp = |op, precision, record| Instruction {
            word: 0,
            op: Op::Float(Float {
                op,
                precision,
                dst: 3,
                a: 4,
                b: 5,
                c: 6,
                record,
            }),
        };
        let double = |op| fp(op, Precision::Double, false);
        let pair = |op| fp(op, Precision::Pair, false);
        let lowered = |word| Instruction {
            word,
            op: alchemii_ppc::lower(word),
        };

        let arithmetic = [double(FloatOp::Mul), double(FloatOp::Add)];
        let plain = fp_flag_kills(&[
            arithmetic[0].clone(),
            double(FloatOp::Move),
            lowered(d(14, 1, 0, 17)), // addi
            lowered(0x7c00_0000),     // cmp
            arithmetic[1].clone(),
        ]);
        assert_eq!(plain, [Some(false), None, None, None, None]);
        assert_eq!(
            fp_flag_kills(&[
                fp(FloatOp::Add, Precision::Double, true),
                arithmetic[1].clone()
            ]),
            [None, None]
        );
        for barrier in [
            double(FloatOp::ReadStatus),
            double(FloatOp::WriteStatus(255)),
            double(FloatOp::SetStatusBit(true)),
            double(FloatOp::MoveStatusField),
            double(FloatOp::StatusImmediate),
            double(FloatOp::Compare {
                ordered: true,
                lane: 0,
            }),
            double(FloatOp::Convert(true)),
            double(FloatOp::Reciprocal),
            double(FloatOp::ReciprocalSqrt),
            fp(FloatOp::Abs, Precision::Double, true),
            fp(FloatOp::Add, Precision::Double, true),
            lowered(d(32, 1, 2, 0)), // lwz
            lowered(d(36, 1, 2, 0)), // stw
            lowered(0x7c00_00a6),    // mfmsr
            lowered(0x4800_0004),    // branch
            lowered(0x7c00_0008),    // trap
            lowered(0x7c00_00ac),    // dcbf
        ] {
            let ops = [arithmetic[0].clone(), barrier, arithmetic[1].clone()];
            assert_eq!(fp_flag_kills(&ops)[0], None, "{:?}", ops[1].op);
        }

        // A paired-single overwrite, directly or after a paired move, needs paired singles
        // to be available before the earlier flags can be dropped.
        let pair_bit = pair(FloatOp::Neg);
        for after in [
            vec![pair(FloatOp::Add)],
            vec![pair_bit.clone(), double(FloatOp::Add)],
        ] {
            let mut ops = vec![arithmetic[0].clone()];
            ops.extend(after);
            assert_eq!(fp_flag_kills(&ops)[0], Some(true));
        }
    }

    fn loop_ops(body: &[u32], options: u32, link: bool) -> Vec<Instruction> {
        let delta = (-4 * body.len() as i32) as u32 & 0xfffc;
        let branch = 16 << 26 | options << 21 | 2 << 16 | delta | u32::from(link);
        body.iter()
            .copied()
            .chain([branch])
            .map(|word| Instruction {
                word,
                op: alchemii_ppc::lower(word),
            })
            .collect()
    }

    #[test]
    fn exact_spins_accept_stable_outputs_and_reject_counters() {
        let nop = 0x6000_0000;
        let stable = loop_ops(&[nop, d(14, 3, 0, 0), nop], 20, false);
        assert!(matches!(idle_shape(&stable), Some(Idle::Spin)));
        let counter = loop_ops(&[nop, d(14, 3, 3, 1), nop], 20, false);
        assert!(idle_shape(&counter).is_none());
    }

    #[test]
    fn recognizes_short_stable_polls() {
        for base in [4, 5] {
            let load = d(40, 3, base, 0x2000);
            let mask = d(28, 3, 3, 1);
            let compare = d(11, 0, 3, 0);
            let poll = [load, mask, compare];
            assert_eq!(
                fast_idle_loop(&loop_ops(&poll, 4, false)),
                Some(vec![(0, 2)])
            );

            let mut body = poll.to_vec();
            body.extend([d(34, 6, base, 2), 0x7c00_06ac, 0x7c00_04ac]); // lbz, eieio, sync
            body.resize(31, 0x6000_0000);
            assert_eq!(
                fast_idle_loop(&loop_ops(&body, 12, false)).unwrap().len(),
                2
            );
            body.push(0x6000_0000);
            assert!(fast_idle_loop(&loop_ops(&body, 12, false)).is_none());
        }
    }

    #[test]
    fn recognizes_polls_that_materialize_or_overwrite_the_base() {
        let lis = d(15, 3, 0, 0xcc00);
        let rlwinm = d(21, 3, 0, (16 << 6) | (16 << 1) | 1);
        for body in [
            [lis, d(40, 0, 3, 0x5000), d(28, 0, 0, 0x8000)],
            [lis, d(40, 3, 3, 0x5000), rlwinm],
        ] {
            assert_eq!(
                fast_idle_loop(&loop_ops(&body, 4, false)),
                Some(vec![(1, 2)])
            );
        }

        // A signed halfword load followed by common non-carry ALU operations.
        let x = |dst: u32, src: u32, rhs: u32, xo: u32| {
            31 << 26 | src << 21 | dst << 16 | rhs << 11 | xo << 1
        };
        let body = [
            lis,
            d(42, 3, 3, 0x5000), // lha
            x(4, 3, 0, 922),     // extsh
            x(4, 4, 0, 954),     // extsb
            x(4, 4, 0, 26),      // cntlzw
            x(4, 4, 3, 24),      // slw
            x(4, 4, 3, 536),     // srw
            d(29, 4, 0, 1),      // andis.
            d(11, 0, 0, 0),      // cmpwi
            d(10, 0, 0, 0),      // cmplwi
        ];
        assert_eq!(
            fast_idle_loop(&loop_ops(&body, 4, false)),
            Some(vec![(1, 2)])
        );
    }

    #[test]
    fn rejects_side_effects_and_loop_carried_inputs() {
        let load = d(40, 3, 4, 0);
        let compare = d(11, 0, 3, 0);
        for body in [
            [load, d(36, 3, 4, 0), compare],                  // store
            [d(41, 3, 4, 2), 0x6000_0000, compare],           // update load
            [load, d(14, 5, 5, 1), compare],                  // drifting counter
            [load, d(14, 4, 0, 1), compare],                  // modified load base
            [d(14, 6, 3, 0), load, compare],                  // reads the previous iteration's load
            [load, 0x4c00_0042, compare], // crnor 0,0,0 reads a loop-carried bit
            [d(14, 3, 3, 4), d(32, 0, 3, 0), d(11, 0, 0, 0)], // advancing pointer
            [load, 0x4c00_012c, compare], // isync
        ] {
            assert!(fast_idle_loop(&loop_ops(&body, 4, false)).is_none());
        }
        assert!(fast_idle_loop(&loop_ops(&[load, compare], 0, false)).is_none());
        assert!(fast_idle_loop(&loop_ops(&[load, compare], 4, true)).is_none());
    }
}
