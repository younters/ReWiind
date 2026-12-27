use crate::{Float as Instruction, *};
use rustc_apfloat::{
    Float, FloatConvert, Round as Rounding, Status, StatusAnd,
    ieee::{Double, Quad, Single},
};
use std::sync::atomic::{AtomicU64, Ordering};

const FX: u32 = 0x8000_0000;
const FEX: u32 = 0x4000_0000;
const VX: u32 = 0x2000_0000;
const OX: u32 = 0x1000_0000;
const UX: u32 = 0x0800_0000;
const ZX: u32 = 0x0400_0000;
const XX: u32 = 0x0200_0000;
const VXSNAN: u32 = 0x0100_0000;
const VXISI: u32 = 0x0080_0000;
const VXIDI: u32 = 0x0040_0000;
const VXZDZ: u32 = 0x0020_0000;
const VXIMZ: u32 = 0x0010_0000;
const VXVC: u32 = 0x0008_0000;
const FR: u32 = 0x0004_0000;
const FI: u32 = 0x0002_0000;
const VXSOFT: u32 = 0x0400;
const VXSQRT: u32 = 0x0200;
const VXCVI: u32 = 0x0100;
const INVALID: u32 = VXSNAN | VXISI | VXIDI | VXZDZ | VXIMZ | VXVC | VXSOFT | VXSQRT | VXCVI;
const CAUSES: u32 = INVALID | OX | UX | ZX | XX;
const ENABLES: u32 = 0xf8;
const ENABLES_AND_ROUNDING: u32 = ENABLES | 3;
const QUIET: u64 = 1 << 51;
const DEFAULT_NAN: u64 = 0x7ff8_0000_0000_0000;

#[inline(always)]
fn signaling(bits: u64) -> bool {
    f64::from_bits(bits).is_nan() && bits & QUIET == 0
}

#[inline(always)]
fn round(fpscr: u32) -> Rounding {
    match fpscr & 3 {
        0 => Rounding::NearestTiesToEven,
        1 => Rounding::TowardZero,
        2 => Rounding::TowardPositive,
        _ => Rounding::TowardNegative,
    }
}

#[inline(always)]
fn sticky_causes(cpu: &mut Cpu, causes: u32) {
    if causes & !cpu.fpscr != 0 {
        cpu.fpscr |= FX;
    }
    cpu.fpscr |= causes;
    cpu.fpscr &= !(VX | FEX);
    if cpu.fpscr & INVALID != 0 {
        cpu.fpscr |= VX;
    }
}

#[inline(always)]
fn status(cpu: &mut Cpu, causes: u32) -> bool {
    sticky_causes(cpu, causes);
    let raised = causes | if causes & INVALID != 0 { VX } else { 0 };
    let enables = cpu.fpscr << 22;
    if enables & cpu.fpscr & (VX | OX | UX | ZX | XX) != 0 {
        cpu.fpscr |= FEX;
    }
    enables & raised & (VX | OX | UX | ZX | XX) != 0
}

#[inline(always)]
fn completed(cpu: &Cpu, enabled: bool) -> bool {
    !enabled || cpu.msr & 0x0900 == 0
}

#[inline(always)]
fn class(bits: u64) -> u32 {
    let value = f64::from_bits(bits);
    let negative = bits >> 63 != 0;
    match value.classify() {
        std::num::FpCategory::Nan => 0x11,
        std::num::FpCategory::Infinite => {
            if negative {
                9
            } else {
                5
            }
        }
        std::num::FpCategory::Zero => {
            if negative {
                0x12
            } else {
                2
            }
        }
        std::num::FpCategory::Subnormal => {
            if negative {
                0x18
            } else {
                0x14
            }
        }
        std::num::FpCategory::Normal => {
            if negative {
                8
            } else {
                4
            }
        }
    }
}

#[inline(always)]
fn classify_result(cpu: &mut Cpu, bits: u64, precision: Precision) {
    let magnitude = f64::from_bits(bits).abs();
    let class = if precision != Precision::Double
        && magnitude != 0.
        && magnitude < f64::from(f32::MIN_POSITIVE)
    {
        if bits >> 63 != 0 { 0x18 } else { 0x14 }
    } else {
        class(bits)
    };
    cpu.fpscr = (cpu.fpscr & !(31 << 12)) | class << 12;
}

#[inline(always)]
fn record(cpu: &mut Cpu, record: bool) {
    if record {
        cpu.condition(1, cpu.fpscr >> 28);
    }
}

fn field_mask(fields: u8) -> u32 {
    (0..8).fold(0, |mask, i| {
        mask | if fields & (1 << i) != 0 {
            15 << (i * 4)
        } else {
            0
        }
    })
}

pub fn evaluate(cpu: &mut Cpu, ins: Instruction) -> Result<()> {
    execute::<true, true, true>(cpu, ins)
}

/// Execute with FP availability and paired-single mode already checked.
/// Returns false if the instruction raises an enabled program exception.
#[cold]
#[inline(never)]
pub fn evaluate_unchecked(cpu: &mut Cpu, ins: Instruction) -> bool {
    execute_inner::<true>(cpu, ins)
}

// Let generated callers specialize the native path while sharing the cold evaluator.
macro_rules! specialize {
    ($($name:ident, $unchecked:ident => $op:expr $(, $kind:ident $(($dead:ident))?)?;)*) => {
        $(pub fn $name(cpu: &mut Cpu, mut ins: Instruction) -> Result<()> {
            ins.op = $op;
            execute::<true, true, true>(cpu, ins)
        }
        specialize!(@unchecked $unchecked, $op $(, $kind $(($dead))?)?);)*
    };
    (@unchecked $name:ident, $op:expr, native($dead:ident)) => {
        /// Execute with FP availability and paired-single mode already checked.
        /// Returns false if the instruction raises an enabled program exception.
        pub fn $name(cpu: &mut Cpu, ins: Instruction) -> bool {
            let ins = Instruction { op: $op, ..ins };
            native_with_record::<false>(cpu, ins) || arithmetic_slow(cpu, ins)
        }

        /// Execute with FP availability and paired-single mode already checked.
        /// A later instruction must overwrite FPRF, FR, and FI before observation or exit.
        /// Returns false if the instruction raises an enabled program exception.
        pub fn $dead(cpu: &mut Cpu, dst: u8, a: u8, b: u8, c: u8, precision: Precision) -> bool {
            let ins = Instruction { op: $op, precision, dst, a, b, c, record: false };
            native_with_record::<true>(cpu, ins) || arithmetic_live_fallback(cpu, ins)
        }
    };
    (@unchecked $name:ident, $op:expr, infallible) => {
        /// Execute with FP availability and paired-single mode already checked.
        pub fn $name(cpu: &mut Cpu, mut ins: Instruction) {
            ins.op = $op;
            execute_inner::<true>(cpu, ins);
        }
    };
    (@unchecked $name:ident, $op:expr) => {
        /// Execute with FP availability and paired-single mode already checked.
        /// Returns false if the instruction raises an enabled program exception.
        pub fn $name(cpu: &mut Cpu, mut ins: Instruction) -> bool {
            ins.op = $op;
            execute_inner::<true>(cpu, ins)
        }
    };
}

specialize! {
    add, add_unchecked => FloatOp::Add, native(add_unchecked_dead_flags);
    sub, sub_unchecked => FloatOp::Sub, native(sub_unchecked_dead_flags);
    mul, mul_unchecked => FloatOp::Mul, native(mul_unchecked_dead_flags);
    div, div_unchecked => FloatOp::Div, native(div_unchecked_dead_flags);
    madd, madd_unchecked => FloatOp::Madd, native(madd_unchecked_dead_flags);
    msub, msub_unchecked => FloatOp::Msub, native(msub_unchecked_dead_flags);
    nmadd, nmadd_unchecked => FloatOp::Nmadd, native(nmadd_unchecked_dead_flags);
    nmsub, nmsub_unchecked => FloatOp::Nmsub, native(nmsub_unchecked_dead_flags);
    reciprocal, reciprocal_unchecked => FloatOp::Reciprocal, native(reciprocal_unchecked_dead_flags);
    estimate_reciprocal_sqrt, estimate_reciprocal_sqrt_unchecked => FloatOp::ReciprocalSqrt;
    abs, abs_unchecked => FloatOp::Abs, infallible;
    neg, neg_unchecked => FloatOp::Neg, infallible;
    nabs, nabs_unchecked => FloatOp::Nabs, infallible;
    move_register, move_register_unchecked => FloatOp::Move, infallible;
    select, select_unchecked => FloatOp::Select, infallible;
    round_single, round_single_unchecked => FloatOp::Round, native(round_single_unchecked_dead_flags);
    sum0, sum0_unchecked => FloatOp::Sum(0), native(sum0_unchecked_dead_flags);
    sum1, sum1_unchecked => FloatOp::Sum(1), native(sum1_unchecked_dead_flags);
    mul_scalar0, mul_scalar0_unchecked => FloatOp::MulScalar(0), native(mul_scalar0_unchecked_dead_flags);
    mul_scalar1, mul_scalar1_unchecked => FloatOp::MulScalar(1), native(mul_scalar1_unchecked_dead_flags);
    madd_scalar0, madd_scalar0_unchecked => FloatOp::MaddScalar(0), native(madd_scalar0_unchecked_dead_flags);
    madd_scalar1, madd_scalar1_unchecked => FloatOp::MaddScalar(1), native(madd_scalar1_unchecked_dead_flags);
}

// Generated regions choose the operation, precision, and liveness at emission time.
// Keep one optimized copy per variant in this crate and share the cold evaluator.
macro_rules! compact_arithmetic {
    ($($kind:ident = $op:ident $(($lane:literal))? => ($($arg:ident),+; [$($reg:tt),+]) {
        $($precision:ident: $live:ident, $dead:ident;)+
    })+) => {
        #[repr(u8)]
        enum ArithmeticOp { $($kind),+ }

        const ARITHMETIC_OPS: &[FloatOp] = &[$(FloatOp::$op $(($lane))?),+];

        $(compact_arithmetic!(@functions false, $kind; ($($arg),+; [$($reg),+]); {
            $($precision: $live, $dead;)+
        });)+

        /// Translated arithmetic returns false with the original state intact
        /// when the instruction must be retried at an exception boundary.
        pub mod region {
            use super::*;
            $(compact_arithmetic!(@functions true, $kind; ($($arg),+; [$($reg),+]); {
                $($precision: $live, $dead;)+
            });)+
        }

        #[cfg(test)]
        fn compact_live_for_test(cpu: &mut Cpu, ins: Instruction) -> Option<bool> {
            match ins.op {
                $(FloatOp::$op $(($lane))? => compact_arithmetic!(@test_call cpu, ins;
                    ($($arg),+); {$($precision: $live;)+}),)+
                _ => None,
            }
        }
    };
    (@test_call $cpu:ident, $ins:ident; $args:tt; {$($precision:ident: $live:ident;)+}) => {
        match $ins.precision {
            $(Precision::$precision => Some(compact_arithmetic!(@call $live, $cpu, $ins; $args)),)+
            #[allow(unreachable_patterns)]
            _ => None,
        }
    };
    (@call $live:ident, $cpu:ident, $ins:ident; ($($arg:ident),+)) => {
        region::$live($cpu, $ins.dst, $($ins.$arg),+)
    };
    (@functions $retry:literal, $kind:ident; $args:tt; {$($precision:ident: $live:ident, $dead:ident;)+}) => {
        $(compact_arithmetic!(@functions $retry, $kind, $precision, $live, $dead; $args);)+
    };
    (@functions $retry:literal, $kind:ident, $precision:ident, $live:ident, $dead:ident;
        ($($arg:ident),+; [$dst:ident, $a:tt, $b:tt, $c:tt])) => {
        /// Execute non-recording arithmetic after checking FP and paired-single availability.
        /// Returns false if the instruction raises an enabled program exception.
        #[inline(never)]
        pub fn $live(cpu: &mut Cpu, $dst: u8, $($arg: u8),+) -> bool {
            compact_arithmetic_inner::<
                { ArithmeticOp::$kind as u8 }, { Precision::$precision as u8 }, false, $retry,
            >(cpu, [$dst, $a, $b, $c])
        }

        /// Execute non-recording arithmetic after checking FP and paired-single availability.
        /// A later instruction must overwrite FPRF, FR, and FI before observation or exit.
        /// Returns false if the instruction raises an enabled program exception.
        #[inline(never)]
        pub fn $dead(cpu: &mut Cpu, $dst: u8, $($arg: u8),+) -> bool {
            compact_arithmetic_inner::<
                { ArithmeticOp::$kind as u8 }, { Precision::$precision as u8 }, true, $retry,
            >(cpu, [$dst, $a, $b, $c])
        }
    };
}

compact_arithmetic! {
    Add = Add => (a, b; [dst, a, b, 0]) {
        Double: add_f64, add_f64_dead;
        Single: add_f32, add_f32_dead;
        Pair: add_ps, add_ps_dead;
    }
    Sub = Sub => (a, b; [dst, a, b, 0]) {
        Double: sub_f64, sub_f64_dead;
        Single: sub_f32, sub_f32_dead;
        Pair: sub_ps, sub_ps_dead;
    }
    Mul = Mul => (a, c; [dst, a, 0, c]) {
        Double: mul_f64, mul_f64_dead;
        Single: mul_f32, mul_f32_dead;
        Pair: mul_ps, mul_ps_dead;
    }
    Div = Div => (a, b; [dst, a, b, 0]) {
        Double: div_f64, div_f64_dead;
        Single: div_f32, div_f32_dead;
        Pair: div_ps, div_ps_dead;
    }
    Madd = Madd => (a, b, c; [dst, a, b, c]) {
        Double: madd_f64, madd_f64_dead;
        Single: madd_f32, madd_f32_dead;
        Pair: madd_ps, madd_ps_dead;
    }
    Msub = Msub => (a, b, c; [dst, a, b, c]) {
        Double: msub_f64, msub_f64_dead;
        Single: msub_f32, msub_f32_dead;
        Pair: msub_ps, msub_ps_dead;
    }
    Nmadd = Nmadd => (a, b, c; [dst, a, b, c]) {
        Double: nmadd_f64, nmadd_f64_dead;
        Single: nmadd_f32, nmadd_f32_dead;
        Pair: nmadd_ps, nmadd_ps_dead;
    }
    Nmsub = Nmsub => (a, b, c; [dst, a, b, c]) {
        Double: nmsub_f64, nmsub_f64_dead;
        Single: nmsub_f32, nmsub_f32_dead;
        Pair: nmsub_ps, nmsub_ps_dead;
    }
    Round = Round => (b; [dst, 0, b, 0]) {
        Single: round_single_f32, round_single_f32_dead;
    }
    Reciprocal = Reciprocal => (b; [dst, 0, b, 0]) {
        Single: reciprocal_f32, reciprocal_f32_dead;
        Pair: reciprocal_ps, reciprocal_ps_dead;
    }
    Sum0 = Sum(0) => (a, b, c; [dst, a, b, c]) {
        Pair: sum0_ps, sum0_ps_dead;
    }
    Sum1 = Sum(1) => (a, b, c; [dst, a, b, c]) {
        Pair: sum1_ps, sum1_ps_dead;
    }
    MulScalar0 = MulScalar(0) => (a, c; [dst, a, 0, c]) {
        Pair: mul_scalar0_ps, mul_scalar0_ps_dead;
    }
    MulScalar1 = MulScalar(1) => (a, c; [dst, a, 0, c]) {
        Pair: mul_scalar1_ps, mul_scalar1_ps_dead;
    }
    MaddScalar0 = MaddScalar(0) => (a, b, c; [dst, a, b, c]) {
        Pair: madd_scalar0_ps, madd_scalar0_ps_dead;
    }
    MaddScalar1 = MaddScalar(1) => (a, b, c; [dst, a, b, c]) {
        Pair: madd_scalar1_ps, madd_scalar1_ps_dead;
    }
    ReciprocalSqrt = ReciprocalSqrt => (b; [dst, 0, b, 0]) {
        Double: rsqrte_f64, rsqrte_f64_dead;
        Pair: rsqrte_ps, rsqrte_ps_dead;
    }
}

#[inline(always)]
fn arithmetic_precision<const PREC: u8>() -> Precision {
    match PREC {
        x if x == Precision::Double as u8 => Precision::Double,
        x if x == Precision::Single as u8 => Precision::Single,
        _ => Precision::Pair,
    }
}

#[inline(always)]
fn compact_arithmetic_inner<
    const OP: u8,
    const PREC: u8,
    const DEAD_FLAGS: bool,
    const RETRY: bool,
>(
    cpu: &mut Cpu,
    regs: [u8; 4],
) -> bool {
    if try_native_arithmetic::<OP, PREC, DEAD_FLAGS>(cpu, regs) {
        return true;
    }
    let [dst, a, b, c] = regs;
    let ins = Instruction {
        op: ARITHMETIC_OPS[OP as usize],
        precision: arithmetic_precision::<PREC>(),
        dst,
        a,
        b,
        c,
        record: false,
    };
    if RETRY {
        compact_arithmetic_fallback(cpu, ins, DEAD_FLAGS)
    } else if DEAD_FLAGS {
        arithmetic_live_fallback(cpu, ins)
    } else {
        arithmetic_slow(cpu, ins)
    }
}

// Native arithmetic only commits on success. Keep the retry snapshot here so
// every translated arithmetic instruction can call without saving a register
// pair and FPSCR across the call.
#[cold]
#[inline(never)]
fn compact_arithmetic_fallback(cpu: &mut Cpu, ins: Instruction, dead_flags: bool) -> bool {
    if dead_flags && native_with_record::<false>(cpu, ins) {
        return true;
    }
    let dst = ins.dst as usize;
    let saved = (cpu.fpscr, cpu.fpr[dst]);
    if arithmetic_slow(cpu, ins) {
        true
    } else {
        (cpu.fpscr, cpu.fpr[dst]) = saved;
        false
    }
}

#[inline(always)]
fn try_native_arithmetic<const OP: u8, const PREC: u8, const DEAD_FLAGS: bool>(
    cpu: &mut Cpu,
    regs: [u8; 4],
) -> bool {
    native_arithmetic::<DEAD_FLAGS>(
        cpu,
        ARITHMETIC_OPS[OP as usize],
        arithmetic_precision::<PREC>(),
        regs,
    )
}

#[inline(always)]
fn execute<const NATIVE: bool, const CHECK_FP: bool, const CHECK_PSE: bool>(
    cpu: &mut Cpu,
    ins: Instruction,
) -> Result<()> {
    if CHECK_FP && cpu.msr & MSR_FP == 0 {
        return Err(Fault::FloatingPointUnavailable.into());
    }
    if CHECK_PSE && ins.precision == Precision::Pair && !cpu.paired_instructions_enabled() {
        return Err(ILLEGAL.into());
    }
    if execute_inner::<NATIVE>(cpu, ins) {
        Ok(())
    } else {
        Err(Fault::Program(0x0010_0000).into())
    }
}

#[inline(always)]
fn execute_inner<const NATIVE: bool>(cpu: &mut Cpu, ins: Instruction) -> bool {
    use FloatOp::*;
    let a = cpu.fpr[ins.a as usize];
    let b = cpu.fpr[ins.b as usize];
    let c = cpu.fpr[ins.c as usize];
    let dst = ins.dst as usize;
    let mut lane_result = cpu.fpr[dst];
    match ins.op {
        Move | Neg | Abs | Nabs | Select | Merge(_, _) => {
            for lane in 0..if ins.precision == Precision::Pair {
                2
            } else {
                1
            } {
                lane_result[lane] = match ins.op {
                    Move => b[lane],
                    Neg => b[lane] ^ (1 << 63),
                    Abs => b[lane] & !(1 << 63),
                    Nabs => b[lane] | (1 << 63),
                    Select => {
                        if f64::from_bits(a[lane]) >= 0. {
                            c[lane]
                        } else {
                            b[lane]
                        }
                    }
                    Merge(first, second) => {
                        if lane == 0 {
                            a[first as usize]
                        } else {
                            b[second as usize]
                        }
                    }
                    _ => unreachable!(),
                };
            }
        }
        ReadStatus => lane_result[0] = 0xfff8_0000_0000_0000 | u64::from(cpu.fpscr),
        WriteStatus(_) | SetStatusBit(_) | MoveStatusField | StatusImmediate => {
            update_status_unchecked(cpu, ins);
            return true;
        }
        Compare { ordered, lane } => {
            return compare_instruction(
                cpu,
                ins.dst >> 2,
                a[lane as usize],
                b[lane as usize],
                ordered,
                ins.record,
            );
        }
        Convert(zero) => return convert_instruction(cpu, ins.dst, b[0], zero, ins.record),
        _ => {
            return (NATIVE && native_with_record::<false>(cpu, ins)) || arithmetic_slow(cpu, ins);
        }
    }
    cpu.fpr[dst] = lane_result;
    record(cpu, ins.record);
    true
}

/// Write FPSCR or move an FPSCR field to CR with FP availability already checked.
pub fn update_status_unchecked(cpu: &mut Cpu, ins: Instruction) {
    use FloatOp::*;
    match ins.op {
        WriteStatus(fields) => {
            let mask = field_mask(fields) & !(VX | FEX | 0x800);
            cpu.fpscr = (cpu.fpscr & !mask) | (cpu.fpr[ins.b as usize][0] as u32 & mask);
            status(cpu, 0);
        }
        SetStatusBit(value) => {
            let mask = (1 << (31 - ins.dst)) & !(VX | FEX | 0x800);
            if value {
                cpu.fpscr |= mask & !CAUSES;
                status(cpu, mask & CAUSES);
            } else {
                cpu.fpscr &= !mask;
                status(cpu, 0);
            }
        }
        MoveStatusField => {
            let shift = 28 - (ins.a >> 2) * 4;
            cpu.condition(ins.dst >> 2, cpu.fpscr >> shift);
            cpu.fpscr &= !((15 << shift) & (CAUSES | FX));
            status(cpu, 0);
        }
        StatusImmediate => {
            let shift = 28 - (ins.dst >> 2) * 4;
            let mask = (15 << shift) & !(VX | FEX | 0x800);
            let immediate = ((ins.b >> 1) & 15) as u32;
            cpu.fpscr = (cpu.fpscr & !mask) | (immediate << shift & mask);
            status(cpu, 0);
        }
        _ => unreachable!("expected an FPSCR update"),
    }
    record(cpu, ins.record);
}

/// Execute a comparison after checking FP and paired-single availability.
/// The caller must also ensure an enabled invalid exception cannot trap.
pub fn compare_unchecked(
    cpu: &mut Cpu,
    dst: u8,
    a: u8,
    b: u8,
    lane: u8,
    ordered: bool,
    record: bool,
) {
    let a = cpu.fpr[a as usize][lane as usize];
    let b = cpu.fpr[b as usize][lane as usize];
    compare_instruction(cpu, dst, a, b, ordered, record);
}

#[inline(always)]
fn compare_instruction(cpu: &mut Cpu, dst: u8, a: u64, b: u64, ordered: bool, rc: bool) -> bool {
    let condition = match f64::from_bits(a).partial_cmp(&f64::from_bits(b)) {
        Some(std::cmp::Ordering::Less) => 8,
        Some(std::cmp::Ordering::Greater) => 4,
        Some(std::cmp::Ordering::Equal) => 2,
        None => return compare_nan(cpu, dst, a, b, ordered, rc),
    };
    status(cpu, 0);
    commit_compare(cpu, dst, condition, rc);
    true
}

#[inline(always)]
fn commit_compare(cpu: &mut Cpu, dst: u8, condition: u32, rc: bool) {
    cpu.condition(dst, condition);
    cpu.fpscr = (cpu.fpscr & !(15 << 12)) | condition << 12;
    record(cpu, rc);
}

#[cold]
#[inline(never)]
fn compare_nan(cpu: &mut Cpu, dst: u8, a: u64, b: u64, ordered: bool, rc: bool) -> bool {
    let signal = signaling(a) || signaling(b);
    let causes = if signal { VXSNAN } else { 0 }
        | if ordered && !(signal && cpu.fpscr & 0x80 != 0) {
            VXVC
        } else {
            0
        };
    let enabled = status(cpu, causes);
    if !completed(cpu, enabled) {
        return false;
    }
    commit_compare(cpu, dst, 1, rc);
    true
}

/// Execute an integer conversion after checking FP availability.
/// The caller must also ensure enabled invalid and inexact exceptions cannot trap.
pub fn convert_unchecked(cpu: &mut Cpu, dst: u8, b: u8, zero: bool, record: bool) {
    let b = cpu.fpr[b as usize][0];
    convert_instruction(cpu, dst, b, zero, record);
}

/// Convert to a signed integer using FPSCR rounding after checking FP availability.
/// The caller must ensure enabled invalid and inexact exceptions cannot trap.
#[inline(never)]
pub fn fctiw_unchecked(cpu: &mut Cpu, dst: u8, b: u8) {
    convert_instruction(cpu, dst, cpu.fpr[b as usize][0], false, false);
}

/// Convert to a signed integer toward zero after checking FP availability.
/// The caller must ensure enabled invalid and inexact exceptions cannot trap.
#[inline(never)]
pub fn fctiwz_unchecked(cpu: &mut Cpu, dst: u8, b: u8) {
    let bits = cpu.fpr[b as usize][0];
    let value = f64::from_bits(bits);
    let old = cpu.fpscr;
    // Both sticky bits are already set and the exception summaries are clear.
    const STICKY: u32 = FX | XX;
    const FAST_MASK: u32 = STICKY | ENABLES | INVALID | VX | FEX;
    if old & FAST_MASK == STICKY && bits << 1 < ((-(i32::MIN as f64)).to_bits() << 1) {
        let inexact = u32::from(value.trunc() != value);
        cpu.fpscr = (old & !(FI | FR)) | (inexact * FI);
        write_integer(cpu, dst, value as i32);
    } else {
        // The full conversion checks the truncated value, including negative
        // fractions that round to i32::MIN.
        convert_toward_zero_slow(cpu, dst, bits);
    }
}

#[cold]
#[inline(never)]
fn convert_toward_zero_slow(cpu: &mut Cpu, dst: u8, bits: u64) {
    convert_instruction(cpu, dst, bits, true, false);
}

#[inline(always)]
fn convert_instruction(cpu: &mut Cpu, dst: u8, bits: u64, zero: bool, rc: bool) -> bool {
    let value = f64::from_bits(bits);
    let rounded = if zero {
        value.trunc()
    } else {
        match round(cpu.fpscr) {
            Rounding::TowardZero => value.trunc(),
            Rounding::TowardPositive => value.ceil(),
            Rounding::TowardNegative => value.floor(),
            _ => value.round_ties_even(),
        }
    };
    if !(i32::MIN as f64..=i32::MAX as f64).contains(&rounded) {
        return convert_invalid(cpu, dst, bits, rounded, rc);
    }
    let inexact = rounded != value;
    cpu.fpscr = (cpu.fpscr & !(FI | FR))
        | if inexact {
            FI | if !zero && rounded.abs() > value.abs() {
                FR
            } else {
                0
            }
        } else {
            0
        };
    let enabled = status(cpu, if inexact { XX } else { 0 });
    write_integer(cpu, dst, rounded as i32);
    record(cpu, rc);
    completed(cpu, enabled)
}

#[inline(always)]
fn write_integer(cpu: &mut Cpu, dst: u8, integer: i32) {
    cpu.fpr[dst as usize][0] = 0xfff8_0000_0000_0000 | u64::from(integer as u32);
}

#[cold]
#[inline(never)]
fn convert_invalid(cpu: &mut Cpu, dst: u8, bits: u64, rounded: f64, rc: bool) -> bool {
    cpu.fpscr &= !(FI | FR);
    let enabled = status(cpu, VXCVI | if signaling(bits) { VXSNAN } else { 0 });
    if !enabled {
        let integer = if rounded.is_nan() {
            i32::MIN
        } else {
            rounded as i32
        };
        write_integer(cpu, dst, integer);
    }
    record(cpu, rc);
    completed(cpu, enabled)
}

#[inline(always)]
fn lane_operands(
    op: FloatOp,
    lane: usize,
    a: [u64; 2],
    b: [u64; 2],
    c: [u64; 2],
) -> (FloatOp, [u64; 3]) {
    use FloatOp::*;
    match op {
        Sum(_) => (Add, [a[0], b[1], 0]),
        MulScalar(source) => (Mul, [a[lane], 0, c[source as usize]]),
        MaddScalar(source) => (Madd, [a[lane], b[lane], c[source as usize]]),
        _ => (op, [a[lane], b[lane], c[lane]]),
    }
}

#[inline(always)]
fn native_with_record<const DEAD_FLAGS: bool>(cpu: &mut Cpu, ins: Instruction) -> bool {
    if !native_arithmetic::<DEAD_FLAGS>(cpu, ins.op, ins.precision, [ins.dst, ins.a, ins.b, ins.c])
    {
        return false;
    }
    if !DEAD_FLAGS {
        record(cpu, ins.record);
    }
    true
}

#[inline(always)]
fn native_arithmetic<const DEAD_FLAGS: bool>(
    cpu: &mut Cpu,
    op: FloatOp,
    precision: Precision,
    [dst, a, b, c]: [u8; 4],
) -> bool {
    let old = cpu.fpscr;
    // NI does not affect the reference evaluator.
    let required = if DEAD_FLAGS { FX | XX } else { 0 };
    if old & (ENABLES_AND_ROUNDING | required) != required
        || matches!(op, FloatOp::Sum(lane) if lane > 1 || precision != Precision::Pair)
    {
        return false;
    }
    let dst = dst as usize;
    let (value, causes, fraction) = if precision == Precision::Pair {
        let a = cpu.fpr[a as usize];
        let b = cpu.fpr[b as usize];
        if DEAD_FLAGS && matches!(op, FloatOp::Add | FloatOp::Sub) {
            let Some(lanes) = native::paired_sum_dead(op == FloatOp::Sub, a, b) else {
                return false;
            };
            cpu.fpr[dst] = lanes;
            return true;
        }
        let c = cpu.fpr[c as usize];
        let class_lane = usize::from(op == FloatOp::Sum(1));
        let (lane_op, operands) = lane_operands(op, class_lane, a, b, c);
        let Some((value, mut causes, mut fraction)) =
            native::arithmetic::<DEAD_FLAGS>(lane_op, operands, precision)
        else {
            return false;
        };
        let other_lane = 1 - class_lane;
        let other = if matches!(op, FloatOp::Sum(_)) {
            c[other_lane]
        } else {
            let (lane_op, operands) = lane_operands(op, other_lane, a, b, c);
            let Some((other, flags, rounded)) =
                native::arithmetic::<DEAD_FLAGS>(lane_op, operands, precision)
            else {
                return false;
            };
            causes |= flags;
            fraction |= rounded;
            other
        };
        let mut lanes = [value, other];
        if class_lane == 1 {
            lanes.swap(0, 1);
        }
        cpu.fpr[dst] = lanes;
        (value, causes, fraction)
    } else {
        use FloatOp::*;
        let lane0 = |reg: u8| cpu.fpr[reg as usize][0];
        let (lane_op, operands) = match op {
            Add | Sub | Div => (op, [lane0(a), lane0(b), 0]),
            Mul => (op, [lane0(a), 0, lane0(c)]),
            Madd | Msub | Nmadd | Nmsub => (op, [lane0(a), lane0(b), lane0(c)]),
            Round | Reciprocal | ReciprocalSqrt => (op, [0, lane0(b), 0]),
            MulScalar(source) => (Mul, [lane0(a), 0, cpu.fpr[c as usize][source as usize]]),
            MaddScalar(source) => (
                Madd,
                [lane0(a), lane0(b), cpu.fpr[c as usize][source as usize]],
            ),
            _ => return false,
        };
        let Some((value, causes, fraction)) =
            native::arithmetic::<DEAD_FLAGS>(lane_op, operands, precision)
        else {
            return false;
        };
        if precision == Precision::Single && cpu.paired_instructions_enabled() {
            cpu.fpr[dst] = [value; 2];
        } else {
            cpu.fpr[dst][0] = value;
        }
        (value, causes, fraction)
    };
    if DEAD_FLAGS {
        // Any following arithmetic commit recomputes VX/FEX. The rounding
        // mode, enables and sticky causes stay the same until that commit.
        return true;
    }
    cpu.fpscr = native_status(old & !(FI | FR | (31 << 12)), causes)
        | fraction
        | (native::result_class(value) << 12);
    true
}

// With enables off, XX is the only possible native cause. Refresh VX and
// FEX even if XX is already sticky: callers can provide an arbitrary FPSCR.
#[inline(always)]
fn native_status(old: u32, causes: u32) -> u32 {
    let fx = (causes & !old) << 6;
    let vx = u32::from(old & INVALID != 0) * VX;
    (old & !(VX | FEX)) | fx | vx | causes
}

#[cold]
#[inline(never)]
fn arithmetic_live_fallback(cpu: &mut Cpu, ins: Instruction) -> bool {
    native_with_record::<false>(cpu, ins) || arithmetic_slow(cpu, ins)
}

#[cold]
#[inline(never)]
fn arithmetic_slow(cpu: &mut Cpu, ins: Instruction) -> bool {
    let a = cpu.fpr[ins.a as usize];
    let b = cpu.fpr[ins.b as usize];
    let c = cpu.fpr[ins.c as usize];
    let dst = ins.dst as usize;
    let mut lanes = cpu.fpr[dst];
    let count = if ins.precision == Precision::Pair {
        2
    } else {
        1
    };
    let mut causes = 0;
    let mut fraction = 0;
    let mode = round(cpu.fpscr);
    for (lane, result) in lanes.iter_mut().enumerate().take(count) {
        if matches!(ins.op, FloatOp::Sum(destination) if lane != destination as usize) {
            *result = c[lane];
            continue;
        }
        let (op, operands) = lane_operands(ins.op, lane, a, b, c);
        let (value, flags, rounded) =
            arithmetic(op, operands, ins.precision, mode, cpu.fpscr & 0x60);
        *result = value;
        causes |= flags;
        fraction |= rounded;
    }
    cpu.fpscr = (cpu.fpscr & !(FI | FR)) | fraction;
    let enabled = status(cpu, causes);
    let suppress =
        causes & INVALID != 0 && cpu.fpscr & 0x80 != 0 || causes & ZX != 0 && cpu.fpscr & 0x10 != 0;
    if !suppress {
        let class_lane = usize::from(ins.op == FloatOp::Sum(1));
        classify_result(cpu, lanes[class_lane], ins.precision);
        if ins.precision == Precision::Single && cpu.paired_instructions_enabled() {
            lanes[1] = lanes[0];
        }
        cpu.fpr[dst] = lanes;
    }
    record(cpu, ins.record);
    completed(cpu, enabled)
}

fn calculate<T: Float>(op: FloatOp, a: T, b: T, c: T, mode: Rounding) -> StatusAnd<T> {
    use FloatOp::*;
    match op {
        Add => a.add_r(b, mode),
        Sub => a.sub_r(b, mode),
        Mul => a.mul_r(c, mode),
        Div => a.div_r(b, mode),
        Madd => a.mul_add_r(c, b, mode),
        Msub => a.mul_add_r(c, -b, mode),
        Reciprocal => T::from_u128(1).value.div_r(b, mode),
        Round => StatusAnd {
            value: b,
            status: Status::OK,
        },
        _ => unreachable!(),
    }
}

#[cold]
#[inline(never)]
fn arithmetic(
    op: FloatOp,
    [a, b, c]: [u64; 3],
    precision: Precision,
    mode: Rounding,
    enables: u32,
) -> (u64, u32, u32) {
    use FloatOp::*;
    let negate = matches!(op, Nmadd | Nmsub);
    let op = match op {
        Nmadd => Madd,
        Nmsub => Msub,
        op => op,
    };
    let operands = match op {
        Reciprocal | ReciprocalSqrt | Round => [b, 0, 0],
        Mul => [a, c, 0],
        Madd | Msub => [a, b, c],
        _ => [a, b, 0],
    };
    if let Some(nan) = operands.into_iter().find(|x| f64::from_bits(*x).is_nan()) {
        return (
            nan | QUIET,
            if operands.into_iter().any(signaling) {
                VXSNAN
            } else {
                0
            },
            0,
        );
    }
    let af = f64::from_bits(a);
    let bf = f64::from_bits(b);
    let cf = f64::from_bits(c);
    let invalid = match op {
        Add if af.is_infinite() && bf.is_infinite() && af != bf => VXISI,
        Sub if af.is_infinite() && bf.is_infinite() && af == bf => VXISI,
        Div if af.is_infinite() && bf.is_infinite() => VXIDI,
        Div if af == 0. && bf == 0. => VXZDZ,
        Mul | Madd | Msub if (af.is_infinite() && cf == 0.) || (af == 0. && cf.is_infinite()) => {
            VXIMZ
        }
        ReciprocalSqrt if bf < 0. => VXSQRT,
        _ => 0,
    };
    if invalid != 0 {
        return (DEFAULT_NAN, invalid, 0);
    }
    if op == ReciprocalSqrt {
        let value = reciprocal_sqrt(b, precision);
        return (value, if bf == 0. { ZX } else { 0 }, 0);
    }
    let as_double = |bits| Double::from_bits(u128::from(bits));
    let as_quad = |bits| {
        let result: StatusAnd<Quad> = as_double(bits).convert(&mut false);
        result.value
    };
    let mut wide = calculate(op, as_quad(a), as_quad(b), as_quad(c), Rounding::TowardZero);
    if wide.status.contains(Status::INEXACT) {
        // Keep the discarded tail in the low bit. The subsequent single conversion
        // then distinguishes exact halfway values from values on either side of them.
        wide.value = Quad::from_bits(wide.value.to_bits() | 1);
    } else if wide.value.is_zero() && mode == Rounding::TowardNegative {
        wide = calculate(op, as_quad(a), as_quad(b), as_quad(c), mode);
    }
    let (mut bits, mut ieee) = if precision == Precision::Double {
        let rounded = calculate(op, as_double(a), as_double(b), as_double(c), mode);
        (rounded.value.to_bits() as u64, rounded.status)
    } else {
        let single: StatusAnd<Single> = wide.value.convert_r(mode, &mut false);
        let rounded: StatusAnd<Double> = single.value.convert(&mut false);
        (rounded.value.to_bits() as u64, single.status | wide.status)
    };
    let mut reference = wide.value;
    let (min_exponent, adjustment) = if precision == Precision::Double {
        (-1022, 1536)
    } else {
        (-126, 192)
    };
    let wrap = if enables & 0x40 != 0
        && (ieee.contains(Status::OVERFLOW)
            || reference.is_finite() && reference.abs() >= quad_power_of_two(2 - min_exponent))
    {
        Some((Status::OVERFLOW, -adjustment))
    } else if enables & 0x20 != 0
        && !reference.is_zero()
        && reference.abs() < quad_power_of_two(min_exponent)
    {
        Some((Status::UNDERFLOW, adjustment))
    } else {
        None
    };
    if let Some((exception, exponent)) = wrap {
        // Scale before rounding to retain the significand that overflow or denormalisation
        // would otherwise discard. A power of two preserves the sticky bit in Quad.
        reference = reference
            .mul_r(quad_power_of_two(exponent), Rounding::TowardZero)
            .value;
        let rounded: StatusAnd<Double> = if precision == Precision::Double {
            reference.convert_r(mode, &mut false)
        } else {
            let single: StatusAnd<Single> = reference.convert_r(mode, &mut false);
            StatusAnd {
                value: single.value.convert(&mut false).value,
                status: single.status,
            }
        };
        bits = rounded.value.to_bits() as u64;
        ieee = exception | rounded.status;
    }
    let bits = if negate && !f64::from_bits(bits).is_nan() {
        bits ^ (1 << 63)
    } else {
        bits
    };
    let mut flags = 0;
    for (flag, bit) in [
        (Status::OVERFLOW, OX),
        (Status::UNDERFLOW, UX),
        (Status::DIV_BY_ZERO, ZX),
        (Status::INEXACT, XX),
        (Status::INVALID_OP, VXISI),
    ] {
        if ieee.contains(flag) {
            flags |= bit;
        }
    }
    if op == Reciprocal {
        // Estimate instructions leave FR and FI undefined and do not set XX.
        return (bits, flags & !XX, 0);
    }
    let fraction = if flags & XX == 0 {
        0
    } else {
        FI | if as_quad(bits).abs() > reference.abs() {
            FR
        } else {
            0
        }
    };
    (bits, flags, fraction)
}

fn quad_power_of_two(exponent: i32) -> Quad {
    Quad::from_bits(((exponent + 16383) as u128) << 112)
}

static SHIFTED_ROOTS: AtomicU64 = AtomicU64::new(0);

/// Square roots `frsqrte` and `ps_rsqrte` have taken, for `--stats`.
pub fn reciprocal_sqrt_roots() -> u64 {
    SHIFTED_ROOTS.load(Ordering::Relaxed)
}

/// `floor(sqrt(significand << 74))` for a significand from 2^52 up to 2^54, the same as
/// `u128::isqrt` but without its 128-bit divisions: a binary64 square root is within 2^12 of
/// the root, one Newton step from the exact remainder brings it within a few units, and the
/// exact remainder settles the last ones. Wasm has no 64 by 64 to 128-bit multiply or
/// 128-bit conversion to binary64 (both are library calls there), so this takes one exact
/// square per step and keeps the remainder up to date with additions.
#[inline]
fn shifted_root(significand: u64) -> u64 {
    debug_assert!((1 << 52..1 << 54).contains(&significand));
    // One thread runs the guest; a lost count on another is acceptable for statistics.
    SHIFTED_ROOTS.store(
        SHIFTED_ROOTS.load(Ordering::Relaxed).wrapping_add(1),
        Ordering::Relaxed,
    );
    let square = u128::from(significand) << 74;
    // A significand of 2^53 or more is even here, so it converts exactly.
    let estimate = (significand as f64).sqrt() * (1u64 << 37) as f64;
    let mut root = estimate as u64;
    // The remainder is below 2^78 in magnitude, so wrapping gives its exact value.
    let remainder = |root: u64| square.wrapping_sub(widening_square(root)) as i128;
    if root != 0 {
        // Below 2^78 in magnitude, so dropping 16 bits leaves an i64. The step only needs
        // to be close: the remainder below is exact.
        let step = ((remainder(root) >> 16) as i64 as f64 * 65536.0 / (2.0 * root as f64)) as i64;
        root = root.saturating_add_signed(step);
    }
    // `square - root^2`, and `root` is the floor of the root once it is in [0, 2 root].
    let mut rest = remainder(root);
    while rest < 0 {
        root -= 1;
        rest += 2 * i128::from(root) + 1;
    }
    while rest > 2 * i128::from(root) {
        rest -= 2 * i128::from(root) + 1;
        root += 1;
    }
    root
}

/// `value * value` in 128 bits.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn widening_square(value: u64) -> u128 {
    u128::from(value) * u128::from(value)
}

#[cfg(target_arch = "wasm32")]
use widening_square_halves as widening_square;

/// `value * value` in 128 bits from 32-bit halves: wasm32 lowers a 128-bit product to a
/// call to `__multi3`.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[inline]
fn widening_square_halves(value: u64) -> u128 {
    let (low, high) = (value & 0xffff_ffff, value >> 32);
    let (ll, lh, hh) = (low * low, low * high, high * high);
    // `2 lh` can exceed 64 bits: add its halves separately.
    let middle = (ll >> 32) + ((lh & 0xffff_ffff) << 1);
    let low_word = (middle << 32) | (ll & 0xffff_ffff);
    let high_word = hh + ((lh >> 32) << 1) + (middle >> 32);
    (u128::from(high_word) << 64) | u128::from(low_word)
}

/// The estimate of `reciprocal_sqrt` for a positive normal input, when the binary64 square
/// root decides it, or `None`.
///
/// The estimate divides by `floor(sqrt(m))` rounded to 53 bits, where `m` is the significand
/// shifted so that the root lies between 2^63 and 2^64. Rounding the floor gives the same
/// double as rounding the root itself, which is what `f64::sqrt` returns scaled by a power of
/// two, unless the floor is a midpoint between two doubles that ties to the even one below
/// while the root is above it, by less than one. The root then rounds up to an odd
/// significand, half an ulp above the real root less at most 2^-11 ulp. So an even root
/// decides the estimate, and so does an odd root whose square exceeds the input by clearly
/// less than the `root * ulp` that such a tie gives. Only those ties and inputs whose odd
/// roots fall in that margin are left to the integer root.
#[inline(always)]
fn fast_reciprocal_sqrt(bits: u64, precision: Precision) -> Option<u64> {
    // Positive and normal: the sign is clear and the biased exponent is 1 to 2046.
    if bits.wrapping_sub(1 << 52) >= 0x7fe0_0000_0000_0000 {
        return None;
    }
    let value = f64::from_bits(bits);
    let root = value.sqrt();
    if root.to_bits() & 1 != 0 && !odd_root_decides(bits, root) {
        return None;
    }
    // A normal input keeps the quotient between 2^-512 and 2^512, as in `reciprocal_sqrt`.
    let estimate = 1. / root;
    Some(if precision == Precision::Double {
        estimate.to_bits()
    } else {
        f64::from(estimate as f32).to_bits()
    })
}

/// Whether an odd binary64 root of `bits` is the rounded floor of the shifted root. Such a
/// root is at most half an ulp above or below the real one, so `root^2 - value` lies within
/// `root * ulp` either way. A tie that rounds differently puts the root more than
/// `(1 - 2^-10) / 2` ulp above, and the excess above `(1 - 2^-10) * root * ulp`, about 0.99902
/// times. The bound of 0.999 leaves about one odd root in 2000 to the integer root; it is
/// 2 * 10^-5 below that, far more than the few roundings in computing either side. Between
/// these input exponents the square, its error and the bound stay normal.
#[inline(always)]
fn odd_root_decides(bits: u64, root: f64) -> bool {
    if !(60..=1980).contains(&(bits >> 52)) {
        return false;
    }
    let excess = root_excess(f64::from_bits(bits), root);
    let ulp = f64::from_bits((root.to_bits() & 0x7ff0_0000_0000_0000) - (52 << 52));
    excess < 0.999 * root * ulp
}

/// `root * root - value`, with at most one rounding.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
fn root_excess(value: f64, root: f64) -> f64 {
    root.mul_add(root, -value)
}

#[cfg(target_arch = "wasm32")]
use split_root_excess as root_excess;

/// `root * root - value` without a fused multiply, which Wasm lacks, from Dekker's exact
/// product. The rounded square is within a factor of two of `value`, so subtracting it is
/// exact, and only the final sum rounds. Direct Wasm computes the same operations in order.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[inline(always)]
fn split_root_excess(value: f64, root: f64) -> f64 {
    let scaled = 134_217_729. * root;
    let high = scaled - (scaled - root);
    let low = root - high;
    let square = root * root;
    let error = ((high * high - square) + 2. * high * low) + low * low;
    (square - value) + error
}

fn reciprocal_sqrt(bits: u64, precision: Precision) -> u64 {
    if let Some(estimate) = fast_reciprocal_sqrt(bits, precision) {
        return estimate;
    }
    let value = f64::from_bits(bits);
    if value == 0. || value.is_infinite() {
        // Preserve the sign on zero input. Negative infinity has already raised VXSQRT.
        return (1. / value).to_bits();
    }
    let biased = ((bits >> 52) & 0x7ff) as i32;
    let mut significand = bits & 0x000f_ffff_ffff_ffff;
    let mut exponent = biased - 1075;
    if biased == 0 {
        let shift = significand.leading_zeros() - 11;
        significand <<= shift;
        exponent = -1074 - shift as i32;
    } else {
        significand |= 1 << 52;
    }
    if exponent % 2 != 0 {
        significand <<= 1;
        exponent -= 1;
    }

    // sqrt(significand << 74) gives the root with 37 extra binary places.
    // With the exponent even, rescaling is an exact power of two.
    let root = shifted_root(significand);
    let scale = f64::from_bits(((1023 + 37 - exponent / 2) as u64) << 52);
    // The root is below 2^64. Host conversion and division round to nearest even, and
    // the quotient lies between 2^-512 and 2^600, so it is the correctly rounded normal
    // double without any range adjustment.
    let estimate = scale / root as f64;
    if precision == Precision::Double {
        estimate.to_bits()
    } else {
        f64::from(estimate as f32).to_bits()
    }
}

mod native;

#[cfg(test)]
mod tests;
