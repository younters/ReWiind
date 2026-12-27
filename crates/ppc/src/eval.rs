use crate::*;
use std::cmp::Ordering;

#[inline]
pub fn integer(cpu: &mut Cpu, op: Assign) {
    let a = op.a.get(cpu);
    let b = op.b.get(cpu);
    if !op.record
        && !op.carry_in
        && !op.carry_out
        && !op.overflow
        && let Some(result) = crate::plain_value(op.op, a, b)
    {
        cpu.gpr[op.dst as usize] = result;
        return;
    }
    let ca = u64::from(cpu.xer & XER_CA != 0);
    let sa = (a as i32) as i64;
    let sb = (b as i32) as i64;
    let shift = b & 63;
    let (result, carry, overflow) = match op.op {
        Alu::Add | Alu::Sub => {
            let sub = op.op == Alu::Sub;
            let cin = if op.carry_in { ca } else { u64::from(sub) };
            let sum = u64::from(if sub { !a } else { a }) + u64::from(b) + cin;
            let signed = (if sub { -sa - 1 } else { sa }) + sb + cin as i64;
            (sum as u32, sum >> 32 != 0, i32::try_from(signed).is_err())
        }
        Alu::Mul => (
            sa.wrapping_mul(sb) as u32,
            false,
            i32::try_from(sa * sb).is_err(),
        ),
        Alu::MulHigh => (((sa * sb) >> 32) as u32, false, false),
        Alu::MulHighUnsigned => (((u64::from(a) * u64::from(b)) >> 32) as u32, false, false),
        Alu::Div => match (a as i32).checked_div(b as i32) {
            Some(value) => (value as u32, false, false),
            None => (if sa < 0 { u32::MAX } else { 0 }, false, true),
        },
        Alu::DivUnsigned => (a.checked_div(b).unwrap_or(0), false, b == 0),
        Alu::Sar => (
            (sa >> shift) as u32,
            sa < 0 && a.trailing_zeros() < shift,
            false,
        ),
        op => (
            match op {
                Alu::And => a & b,
                Alu::AndNot => a & !b,
                Alu::Or => a | b,
                Alu::OrNot => a | !b,
                Alu::Xor => a ^ b,
                Alu::Eqv => !(a ^ b),
                Alu::Nand => !(a & b),
                Alu::Nor => !(a | b),
                Alu::Shl => a.checked_shl(shift).unwrap_or(0),
                Alu::Shr => a.checked_shr(shift).unwrap_or(0),
                Alu::ExtendByte => a as i8 as i32 as u32,
                Alu::ExtendHalf => a as i16 as i32 as u32,
                Alu::LeadingZeros => a.leading_zeros(),
                _ => unreachable!(),
            },
            false,
            false,
        ),
    };
    if op.carry_out {
        cpu.xer = (cpu.xer & !XER_CA) | if carry { XER_CA } else { 0 };
    }
    if op.overflow {
        cpu.xer = (cpu.xer & !XER_OV) | if overflow { XER_OV | XER_SO } else { 0 };
    }
    cpu.gpr[op.dst as usize] = result;
    if op.record {
        compare(cpu, 0, (result as i32).cmp(&0));
    }
}

#[inline]
pub fn compare(cpu: &mut Cpu, field: u8, order: Ordering) {
    let condition = match order {
        Ordering::Less => 8,
        Ordering::Greater => 4,
        Ordering::Equal => 2,
    };
    cpu.condition(field, condition | (cpu.xer >> 31));
}

fn supervisor(cpu: &Cpu) -> Result<()> {
    if cpu.msr & MSR_PR != 0 {
        Err(PRIVILEGED.into())
    } else {
        Ok(())
    }
}

fn branch(cpu: &mut Cpu, b: Branch, next: u32) -> u32 {
    let target = b.direct(cpu.pc).unwrap_or(match b.target {
        Target::Link => cpu.lr & !3,
        Target::Count => cpu.ctr & !3,
        _ => next,
    });
    if b.link {
        cpu.lr = next;
    }
    let ctr = if b.options & 4 != 0 {
        true
    } else {
        cpu.ctr = cpu.ctr.wrapping_sub(1);
        (cpu.ctr == 0) == (b.options & 2 != 0)
    };
    let cr =
        b.options & 16 != 0 || ((cpu.cr >> (31 - b.condition)) & 1 != 0) == (b.options & 8 != 0);
    if ctr && cr { target } else { next }
}

/// Execute one lowered instruction through the spec 01 section 5 reference evaluator.
#[inline(always)]
pub fn evaluate(state: &mut impl State, op: &Op) -> Result<()> {
    let cpu = state.cpu();
    let mut next = cpu.pc.wrapping_add(4);
    match *op {
        Op::Assign(op) => integer(cpu, op),
        Op::Branch(op) => next = branch(cpu, op, next),
        Op::Compare {
            field,
            a,
            b,
            signed,
        } => {
            let a = a.get(cpu);
            let b = b.get(cpu);
            compare(
                cpu,
                field,
                if signed {
                    (a as i32).cmp(&(b as i32))
                } else {
                    a.cmp(&b)
                },
            );
        }
        Op::Rotate {
            dst,
            src,
            shift,
            mask,
            insert,
            record,
        } => {
            let old = if insert {
                cpu.gpr[dst as usize] & !mask
            } else {
                0
            };
            let result = old | (cpu.gpr[src as usize].rotate_left(shift.get(cpu)) & mask);
            cpu.gpr[dst as usize] = result;
            if record {
                compare(cpu, 0, (result as i32).cmp(&0));
            }
        }
        Op::CrBit { dst, a, b, table } => {
            let index = ((cpu.cr >> (31 - a)) & 1) * 2 + ((cpu.cr >> (31 - b)) & 1);
            let shift = 31 - dst;
            cpu.cr = (cpu.cr & !(1 << shift)) | (u32::from(table >> index & 1) << shift);
        }
        Op::CrField { dst, src } => cpu.condition(dst, cpu.cr >> (28 - 4 * src)),
        Op::Memory(op) => transfer(state, op)?,
        _ => return evaluate_other(state, op),
    }
    state.cpu().pc = next;
    Ok(())
}

#[cold]
#[inline(never)]
fn evaluate_other(state: &mut impl State, op: &Op) -> Result<()> {
    let cpu = state.cpu();
    let mut next = cpu.pc.wrapping_add(4);
    match *op {
        Op::Illegal => return Err(ILLEGAL.into()),
        Op::Unsupported(ref instruction) => {
            return Err(Error::Fatal(format!(
                "unsupported instruction {instruction} at {:#010x}",
                cpu.pc
            )));
        }
        Op::Noop { supervisor: true } => {
            // `tlbie` and `tlbsync`, the only supervisor no-ops.
            supervisor(cpu)?;
            state.translation_changed();
        }
        Op::Noop { supervisor: false } | Op::InstructionSync => {}
        Op::Trap { options, a, b } => {
            let a = a.get(cpu);
            let b = b.get(cpu);
            let sa = a as i32;
            let sb = b as i32;
            if (sa < sb && options & 16 != 0)
                || (sa > sb && options & 8 != 0)
                || (a == b && options & 4 != 0)
                || (a < b && options & 2 != 0)
                || (a > b && options & 1 != 0)
            {
                return Err(TRAP.into());
            }
        }
        Op::Cache { kind, address } => {
            let address = address.get(cpu);
            match kind {
                Cache::InvalidateInstruction => state.invalidate(address)?,
                Cache::Zero | Cache::ZeroLocked => {
                    zero_cache_line(state, address, kind == Cache::ZeroLocked)?;
                }
                Cache::InvalidateData => {
                    supervisor(cpu)?;
                    check_cache_translation(state, address, true)?;
                }
                Cache::Probe | Cache::ProbeStore => {
                    check_cache_translation(state, address, kind == Cache::ProbeStore)?
                }
                Cache::Touch => {}
            }
        }
        Op::Special {
            reg,
            special,
            write,
        } => special_access(state, reg, special, write)?,
        Op::Float(op) => crate::float::evaluate(cpu, op)?,
        Op::SystemCall => return Err(Fault::SystemCall.into()),
        Op::ReturnFromInterrupt => {
            supervisor(cpu)?;
            next = cpu.spr[26] & !3;
            const RESTORE: u32 = 0x87c0_ff73;
            cpu.msr = (cpu.spr[27] & RESTORE) | (cpu.msr & 0x0001_0008);
        }
        _ => unreachable!("common operation handled by evaluate"),
    }
    state.cpu().pc = next;
    Ok(())
}

fn special_access(state: &mut impl State, reg: u8, special: Special, write: bool) -> Result<()> {
    let reg = reg as usize;
    let cpu = state.cpu();
    let value = cpu.gpr[reg];
    match special {
        Special::Spr(spr) if write => state.write_spr(spr, value)?,
        Special::Spr(spr) => {
            let value = state.read_spr(spr)?;
            state.cpu().gpr[reg] = value;
        }
        Special::Msr => {
            supervisor(cpu)?;
            if write {
                cpu.msr = value & MSR_MASK;
            } else {
                cpu.gpr[reg] = cpu.msr;
            }
        }
        Special::Segment(_) | Special::SegmentIndirect(_) => {
            supervisor(cpu)?;
            let index = match special {
                Special::Segment(index) => index as usize,
                Special::SegmentIndirect(reg) => (cpu.gpr[reg as usize] >> 28) as usize,
                _ => unreachable!(),
            };
            if write {
                cpu.sr[index] = value & 0xf0ff_ffff;
                state.translation_changed();
            } else {
                cpu.gpr[reg] = cpu.sr[index];
            }
        }
        Special::Cr => cpu.gpr[reg] = cpu.cr,
        Special::CrMask(mask) => {
            for i in 0..8 {
                if mask & (0x80 >> i) != 0 {
                    cpu.condition(i, value >> (28 - 4 * i));
                }
            }
        }
        Special::XerToCr(field) => {
            cpu.condition(field, cpu.xer >> 28);
            cpu.xer &= !(XER_SO | XER_OV | XER_CA);
        }
    }
    Ok(())
}

pub fn transfer(state: &mut impl State, op: Transfer) -> Result<()> {
    let cpu = state.cpu();
    let address = op.address.get(cpu);
    let reg = op.register as usize;
    let paired = cpu.spr[920] & HID2_PSE != 0;
    let floating = matches!(
        op.kind,
        TransferKind::Float(_) | TransferKind::FloatInteger | TransferKind::Quantized { .. }
    );
    if floating && cpu.msr & MSR_FP == 0 {
        return Err(Fault::FloatingPointUnavailable.into());
    }
    let width = match op.kind {
        TransferKind::Unsigned(width)
        | TransferKind::Reverse(width)
        | TransferKind::Float(width) => width,
        TransferKind::SignedHalf => 2,
        TransferKind::String(count) => {
            if cpu.msr & 1 != 0 {
                return Err(Fault::Alignment(address).into());
            }
            let count = count.unwrap_or((cpu.xer & 127) as u8);
            if !op.store {
                let includes =
                    |register: u8| (register.wrapping_sub(op.register) & 31) < count.div_ceil(4);
                if op.address.base.is_some_and(includes)
                    || (count != 0 && matches!(op.address.offset, Value::Reg(rb) if includes(rb)))
                {
                    return Err(ILLEGAL.into());
                }
            }
            string(state, address, reg, count, op.store)?;
            return Ok(());
        }
        TransferKind::Quantized { gqr, single } => {
            if !cpu.paired_instructions_enabled() {
                return Err(ILLEGAL.into());
            }
            quantized(state, address, reg, gqr, single, op.store)?;
            if op.update {
                state.cpu().gpr[op
                    .address
                    .base
                    .expect("update addressing requires a base register")
                    as usize] = address;
            }
            return Ok(());
        }
        TransferKind::Multiple => {
            if !address.is_multiple_of(4) || cpu.msr & 1 != 0 {
                return Err(Fault::Alignment(address).into());
            }
            // `lmw` with rA among the loaded registers is an invalid form. Game code relies on
            // it completing (a context restore through `lmw r0,0(r3)`), so it loads every
            // register from the effective address computed before the transfer and rA keeps
            // the loaded word. Inferred from the guest's code, not from a spec (see QUESTIONS.md).
            multiple(state, address, reg, op.store)?;
            return Ok(());
        }
        TransferKind::External => {
            if cpu.spr[282] >> 31 == 0 || !address.is_multiple_of(4) {
                return Err(Fault::Storage {
                    address,
                    cause: 0x0010_0000 | if op.store { 0x0200_0000 } else { 0 },
                    instruction: false,
                }
                .into());
            }
            4
        }
        _ => 4,
    };
    if matches!(
        op.kind,
        TransferKind::Reserve
            | TransferKind::Conditional
            | TransferKind::FloatInteger
            | TransferKind::Float(_)
    ) && !address.is_multiple_of(4)
    {
        return Err(Fault::Alignment(address).into());
    }
    let access = Access { address, width };
    let reverse = |value: u64| {
        if width == 2 {
            (value as u16).swap_bytes() as u64
        } else {
            (value as u32).swap_bytes() as u64
        }
    };
    if op.store {
        let value = match op.kind {
            TransferKind::Float(4) => u64::from(narrow_single(cpu.fpr[reg][0])),
            TransferKind::Float(_) | TransferKind::FloatInteger => cpu.fpr[reg][0],
            TransferKind::Reverse(_) => reverse(cpu.gpr[reg] as u64),
            _ => cpu.gpr[reg] as u64,
        };
        let store = Store { access, value };
        if op.kind == TransferKind::Conditional {
            let success = state.conditional_store(store)?;
            let cpu = state.cpu();
            cpu.condition(0, (u32::from(success) * 2) | (cpu.xer >> 31));
        } else {
            state.store(store)?;
        }
    } else {
        let value = state.load(access)?;
        if op.kind == TransferKind::Reserve {
            state.reserve(address)?;
        }
        let cpu = state.cpu();
        match op.kind {
            TransferKind::Float(4) => {
                let value = widen_single(value as u32);
                cpu.fpr[reg][0] = value;
                if paired {
                    cpu.fpr[reg][1] = value;
                }
            }
            TransferKind::Float(_) => cpu.fpr[reg][0] = value,
            TransferKind::SignedHalf => cpu.gpr[reg] = value as i16 as i32 as u32,
            TransferKind::Reverse(_) => cpu.gpr[reg] = reverse(value) as u32,
            _ => cpu.gpr[reg] = value as u32,
        }
    }
    if op.update {
        state.cpu().gpr[op
            .address
            .base
            .expect("update addressing requires a base register")
            as usize] = address;
    }
    Ok(())
}

fn multiple(state: &mut impl State, address: u32, start: usize, store: bool) -> Result<()> {
    let accesses = (start..32).map(|i| {
        (
            i,
            Access {
                address: address.wrapping_add(4 * (i - start) as u32),
                width: 4,
            },
        )
    });
    for (_, access) in accesses.clone() {
        state.check(access, store)?;
    }
    if store {
        for (i, access) in accesses {
            let value = u64::from(state.cpu().gpr[i]);
            state.store(Store { access, value })?;
        }
    } else {
        let mut values = [0; 32];
        for (i, access) in accesses {
            values[i] = state.load(access)? as u32;
        }
        state.cpu().gpr[start..].copy_from_slice(&values[start..]);
    }
    Ok(())
}

fn string(
    state: &mut impl State,
    address: u32,
    start: usize,
    count: u8,
    store: bool,
) -> Result<()> {
    let accesses = (0..usize::from(count)).map(|i| {
        (
            i,
            Access {
                address: address.wrapping_add(i as u32),
                width: 1,
            },
        )
    });
    for (_, access) in accesses.clone() {
        state.check(access, store)?;
    }
    let mut values = state.cpu().gpr;
    for (i, access) in accesses {
        let register = (start + i / 4) % 32;
        let shift = (3 - i % 4) * 8;
        if store {
            state.store(Store {
                access,
                value: ((values[register] >> shift) & 255) as u64,
            })?;
        } else {
            if shift == 24 {
                values[register] = 0;
            }
            values[register] |= (state.load(access)? as u32) << shift;
        }
    }
    if !store {
        state.cpu().gpr = values;
    }
    Ok(())
}

fn quantized(
    state: &mut impl State,
    address: u32,
    reg: usize,
    gqr: u8,
    single: bool,
    store: bool,
) -> Result<()> {
    let cpu = state.cpu();
    let control = cpu.spr[912 + gqr as usize] >> if store { 0 } else { 16 };
    let scale = ((control >> 8) & 63) as i32;
    let scale = if scale >= 32 { scale - 64 } else { scale };
    let kind = control & 7;
    let (width, min, max) = match kind {
        0 => (4, 0., 0.),
        4 => (1, 0., 255.),
        5 => (2, 0., 65535.),
        6 => (1, -128., 127.),
        7 => (2, -32768., 32767.),
        _ => return Err(ILLEGAL.into()),
    };
    if kind == 0 && !address.is_multiple_of(4) {
        return Err(Fault::Alignment(address).into());
    }
    let count = if single { 1 } else { 2 };
    let mut lanes = cpu.fpr[reg];
    let accesses = |lane: usize| Access {
        address: address.wrapping_add((lane as u32) * u32::from(width)),
        width,
    };
    for lane in 0..count {
        state.check(accesses(lane), store)?;
    }
    for (lane, bits) in lanes.iter_mut().take(count).enumerate() {
        let access = accesses(lane);
        if store {
            let f = f64::from_bits(*bits);
            let value = if kind == 0 {
                u64::from(quantized_single(*bits))
            } else {
                let value = if f.is_nan() {
                    if f.is_sign_negative() { min } else { max }
                } else {
                    (f * f64::from_bits(((1023 + scale) as u64) << 52)).clamp(min, max)
                };
                value as i32 as u64
            };
            state.store(Store { access, value })?;
        } else {
            let value = state.load(access)?;
            let f = match kind {
                0 => f64::from_bits(widen_single(value as u32)),
                6 => value as i8 as f64,
                7 => value as i16 as f64,
                _ => value as f64,
            };
            *bits = (if kind == 0 {
                f
            } else {
                f * f64::from_bits(((1023 - scale) as u64) << 52)
            })
            .to_bits();
        }
    }
    if !store {
        if single {
            lanes[1] = 1f64.to_bits();
        }
        state.cpu().fpr[reg] = lanes;
    }
    Ok(())
}

// Preserve the payload and signaling bit when transferring NaNs between formats.
#[inline]
pub fn widen_single(bits: u32) -> u64 {
    if bits & 0x7f80_0000 == 0x7f80_0000 {
        (u64::from(bits >> 31) << 63) | 0x7ff0_0000_0000_0000 | (u64::from(bits & 0x7f_ffff) << 29)
    } else {
        f64::from(f32::from_bits(bits)).to_bits()
    }
}

#[inline]
pub fn narrow_single(bits: u64) -> u32 {
    let exponent = (bits >> 52) & 0x7ff;
    let sign = (bits >> 32) as u32 & 0x8000_0000;
    if (874..=896).contains(&exponent) {
        let significand = (bits & 0x000f_ffff_ffff_ffff) | (1 << 52);
        sign | (significand >> (29 + 897 - exponent)) as u32
    } else {
        // Retain PowerPC bits 0, 1, and 5 through 34, in that order.
        sign | ((bits >> 32) as u32 & 0x4000_0000) | ((bits >> 29) as u32 & 0x3fff_ffff)
    }
}

#[inline]
pub fn quantized_single(bits: u64) -> u32 {
    if f64::from_bits(bits).is_nan() {
        let payload = ((bits >> 29) as u32) & 0x7f_ffff;
        ((bits >> 32) as u32 & 0x8000_0000) | 0x7f80_0000 | payload.max(1)
    } else {
        (f64::from_bits(bits) as f32).to_bits()
    }
}

/// Zero a data-cache line after checking the address and all eight stores (spec 01, cache instructions).
pub fn zero_cache_line(state: &mut impl State, address: u32, locked: bool) -> Result<()> {
    if !locked {
        state.check_cache_zero(address)?;
    } else if state.cpu().spr[920] & HID2_LCE == 0 || !(0xe000_0000..0xe000_4000).contains(&address)
    {
        return Err(ILLEGAL.into());
    }
    let base = address & !31;
    let accesses = (0..32).step_by(4).map(|offset| Access {
        address: base + offset,
        width: 4,
    });
    for access in accesses.clone() {
        state.check(access, true)?;
    }
    for access in accesses {
        let result = state.store(Store { access, value: 0 });
        result?;
    }
    Ok(())
}

/// Probe data-cache translation, treating absent mappings as no-ops (spec 01, cache instructions).
pub fn check_cache_translation(state: &mut impl State, address: u32, write: bool) -> Result<()> {
    let result = if write {
        state.check_cache_store_translation(address)
    } else {
        state.check(Access { address, width: 1 }, false)
    };
    match result {
        Err(Error::Fault(Fault::Storage {
            cause: 0x4000_0000 | 0x4200_0000,
            instruction: false,
            ..
        })) => Ok(()),
        result => result,
    }
}
