//! Floating-point operations without a call, for the state games run in: rounding to nearest,
//! no exceptions enabled, and `FPSCR[FX, XX]` already set. Results and FPSCR are those of
//! `ppc::float`; whatever the code here cannot decide goes to the evaluator's helper.
//!
//! Single and paired results are computed in binary64 and then rounded to binary32. That gives
//! the right result, and tells FR and FI, unless the low bits of the binary64 value are zero or
//! a binary32 midpoint. Then `FloatExact` looks whether the binary64 value was exact.

use super::*;
use ppc::{FloatOp, HID2_PSE, MSR_FP, Precision};

// Operands and temporaries, all caller-saved.
const VA: u8 = 0;
const VB: u8 = 1;
const VC: u8 = 2;
/// The binary64 result, in both lanes.
const WIDE: u8 = 3;
/// `WIDE` rounded to binary32 and widened again.
const ROUNDED: u8 = 4;
const V5: u8 = 5;
const V6: u8 = 6;
/// Constants that stay loaded until the next call: the magnitudes between which every binary32
/// value and its neighbours are normal, and the sign bit.
const VMIN: u8 = 16;
const VMAX: u8 = 17;
const VSIGN: u8 = 18;
const V19: u8 = 19;
const V20: u8 = 20;
const V21: u8 = 21;
const V22: u8 = 22;
const V23: u8 = 23;

const MIN_BITS: u64 = (1023 - 125) << 52;
const MAX_BITS: u64 = (1023 + 127) << 52;
/// Products and dividends above this leave a residual that binary64 holds exactly.
const TINY_BITS: u64 = (1023 - 900) << 52;

const FX_XX: u32 = 0x8200_0000;
/// FX, FEX, XX, the exception enables and the rounding mode.
const STATE_MASK: u32 = 0xc200_00fb;
/// `FPSCR[FR, FI, FPRF]`.
const RESULT_LSB: u32 = 12;
const RESULT_BITS: u32 = 7;
const FI_BIT: u32 = 5;
const FR_BIT: u32 = 6;

/// Instruction words with registers zero.
pub(super) mod op {
    pub const FADD_2D: u32 = 0x4e60_d400;
    pub const FSUB_2D: u32 = 0x4ee0_d400;
    pub const FMUL_2D: u32 = 0x6e60_dc00;
    pub const FDIV_2D: u32 = 0x6e60_fc00;
    pub const FMLA_2D: u32 = 0x4e60_cc00;
    pub const FMLS_2D: u32 = 0x4ee0_cc00;
    pub const FMUL_2D_LANE0: u32 = 0x4fc0_9000;
    pub const FMUL_2D_LANE1: u32 = 0x4fc0_9800;
    pub const FMLA_2D_LANE0: u32 = 0x4fc0_1000;
    pub const FMLA_2D_LANE1: u32 = 0x4fc0_1800;
    pub const FCMEQ_2D: u32 = 0x4e60_e400;
    pub const FACGE_2D: u32 = 0x6e60_ec00;
    pub const FACGT_2D: u32 = 0x6ee0_ec00;
    pub const FCMEQ0_2D: u32 = 0x4ee0_d800;
    pub const FCMGE0_2D: u32 = 0x6ee0_c800;
    pub const CMEQ_2D: u32 = 0x6ee0_8c00;
    pub const CMEQ0_2D: u32 = 0x4ee0_9800;
    pub const AND: u32 = 0x4e20_1c00;
    pub const BIC: u32 = 0x4e60_1c00;
    pub const ORR: u32 = 0x4ea0_1c00;
    pub const BSL: u32 = 0x6e60_1c00;
    pub const UMINP_4S: u32 = 0x6ea0_ac00;
    pub const UZP1_4S: u32 = 0x4e80_1800;
    pub const XTN_4H: u32 = 0x0e61_2800;
    pub const FNEG_2D: u32 = 0x6ee0_f800;
    pub const FABS_2D: u32 = 0x4ee0_f800;
    pub const FCVTN_2S: u32 = 0x0e61_6800;
    pub const FCVTL_2D: u32 = 0x0e61_7800;
    pub const SHL_2D_35: u32 = 0x4f63_5400;
    pub const SHL_2D_36: u32 = 0x4f64_5400;
    pub const DUP_2D_LANE0: u32 = 0x4e08_0400;
    pub const DUP_2D_LANE1: u32 = 0x4e18_0400;
    pub const DUP_2D_X: u32 = 0x4e08_0c00;
    pub const INS_D0_D0: u32 = 0x6e08_0400;
    pub const INS_D1_D1: u32 = 0x6e18_4400;
    pub const FADD_D: u32 = 0x1e60_2800;
    pub const FSUB_D: u32 = 0x1e60_3800;
    pub const FMUL_D: u32 = 0x1e60_0800;
    pub const FDIV_D: u32 = 0x1e60_1800;
    /// `rd = rn * rm + ra`, with `ra` at bit 10.
    pub const FMADD_D: u32 = 0x1f40_0000;
    /// `rd = rn * rm - ra`.
    pub const FNMSUB_D: u32 = 0x1f60_8000;
    pub const FCMEQ_2S: u32 = 0x0e20_e400;
    pub const XTN_2S: u32 = 0x0ea1_2800;
    pub const FCVTZS_2D: u32 = 0x4ee1_b800;
    pub const SCVTF_2D: u32 = 0x4e61_d800;
    pub const SQXTN_2S: u32 = 0x0ea1_4800;
    pub const SQXTN_4H: u32 = 0x0e61_4800;
    pub const SQXTN_8B: u32 = 0x0e21_4800;
    pub const SQXTUN_4H: u32 = 0x2e61_2800;
    pub const SQXTUN_8B: u32 = 0x2e21_2800;
    pub const SXTL_8H: u32 = 0x0f08_a400;
    pub const SXTL_4S: u32 = 0x0f10_a400;
    pub const SXTL_2D: u32 = 0x0f20_a400;
    pub const UXTL_8H: u32 = 0x2f08_a400;
    pub const UXTL_4S: u32 = 0x2f10_a400;
    pub const UXTL_2D: u32 = 0x2f20_a400;
    pub const FMOV_2D_ONE: u32 = 0x6f03_f600;
    pub const FMOV_D_X: u32 = 0x9e67_0000;
    pub const FCMP_D: u32 = 0x1e60_2000;
    pub const FABS_D: u32 = 0x1e60_c000;
    pub const FRINTZ_D: u32 = 0x1e65_c000;
    pub const FMOV_X_D: u32 = 0x9e66_0000;
    pub const FCVTZS_W_D: u32 = 0x1e78_0000;
    pub const LDR_Q: u32 = 0x3dc0_0000;
    pub const STR_Q: u32 = 0x3d80_0000;
    pub const LDR_D: u32 = 0xfd40_0000;
    pub const STR_D: u32 = 0xfd00_0000;
}

/// The evaluator's operation behind an inline one: from the operation's own guard, or from a
/// result the inline code cannot decide.
pub(super) struct FloatCall {
    label: Label,
    resume: Label,
    abort: Label,
    /// The operation came with the guard for the rest of the block: check again, and leave the
    /// block after the operation if the state still is another.
    recheck: Option<Label>,
    ins: Float,
    constants: bool,
    live_regs: Vec<u8>,
}

/// An arithmetic result whose binary64 value may be exact.
pub(super) struct FloatExact {
    label: Label,
    resume: Label,
    call: Label,
    ins: Float,
    dead: bool,
}

/// Arithmetic with both lanes at work, by the shape of its operands.
fn paired(ins: Float) -> bool {
    ins.precision == Precision::Pair && !matches!(ins.op, FloatOp::Sum(_))
}

fn is_arithmetic(op: FloatOp) -> bool {
    use FloatOp::*;
    matches!(
        op,
        Add | Sub
            | Mul
            | Div
            | Madd
            | Msub
            | Nmadd
            | Nmsub
            | Round
            | Reciprocal
            | ReciprocalSqrt
            | Sum(_)
            | MulScalar(_)
            | MaddScalar(_)
    )
}

fn is_inline(ins: Float) -> bool {
    use FloatOp::*;
    let pair = ins.precision == Precision::Pair;
    !ins.record
        && match ins.op {
            Add | Sub | Mul | Div | Madd | Msub | Nmadd | Nmsub => {
                ins.precision != Precision::Double
            }
            Round => ins.precision == Precision::Single,
            Sum(lane) | MulScalar(lane) | MaddScalar(lane) => pair && lane < 2,
            Merge(a, b) => pair && a < 2 && b < 2,
            Move | Neg | Abs | Nabs | Select | Compare { .. } => true,
            Convert(zero) => zero && !pair,
            _ => false,
        }
}

fn writes_state(op: FloatOp) -> bool {
    use FloatOp::*;
    matches!(
        op,
        WriteStatus(_) | SetStatusBit(_) | MoveStatusField | StatusImmediate
    )
}

/// Whether arithmetic overwrites `FPSCR[FR, FI, FPRF]` before the block can end or anything can
/// read them.
fn result_status_is_dead(rest: &[CompiledInsn]) -> bool {
    use FloatOp::*;
    for insn in rest {
        match insn.op {
            Op::Float(next) if is_arithmetic(next.op) => return true,
            Op::Float(Float {
                op: Merge(..) | Move | Neg | Abs | Nabs | Select | Compare { .. } | Convert(_),
                record: false,
                ..
            })
            | Op::Noop { supervisor: false }
            | Op::Assign(_)
            | Op::Compare { .. }
            | Op::Rotate { .. }
            | Op::CrBit { .. }
            | Op::CrField { .. } => {}
            _ => return false,
        }
    }
    false
}

impl Lowerer {
    pub(super) fn fpr_off(&self, reg: u8, lane: u8) -> u32 {
        self.lay.fpr + 16 * u32::from(reg) + 8 * u32::from(lane)
    }

    pub(super) fn load_pair(&mut self, vd: u8, reg: u8) {
        let at = self.fpr_off(reg, 0);
        self.a.simd_memory(op::LDR_Q, vd, M_REG, at, 16);
    }

    fn load_lane(&mut self, vd: u8, reg: u8, lane: u8) {
        let at = self.fpr_off(reg, lane);
        self.a.simd_memory(op::LDR_D, vd, M_REG, at, 8);
    }

    fn splat(&mut self, vd: u8, bits: u64) {
        self.a.mov_imm64(T0, bits);
        self.a.simd(op::DUP_2D_X, vd, T0, 0);
    }

    pub(super) fn emit_float_constants(&mut self) {
        self.splat(VMIN, MIN_BITS);
        self.splat(VMAX, MAX_BITS);
        self.splat(VSIGN, 1 << 63);
    }

    /// Go to `other` unless FP and paired singles are on and FPSCR is in the usual state. Later
    /// operations of the block rely on it.
    fn emit_float_guard(&mut self, other: Label) {
        self.a.ldr32_uoff(T0, M_REG, self.lay.msr);
        self.a.tst32_imm(T0, MSR_FP);
        self.a.b_cond(Cond::Eq, other);
        self.a.ldr32_uoff(T0, M_REG, self.lay.spr + 4 * 920);
        self.a.tst32_imm(T0, HID2_PSE);
        self.a.b_cond(Cond::Eq, other);
        self.a.ldr32_uoff(T0, M_REG, self.lay.fpscr);
        self.a.mov_imm32(T1, STATE_MASK);
        self.a.and32(T0, T0, T1);
        self.a.mov_imm32(T1, FX_XX);
        self.a.cmp32(T0, T1);
        self.a.b_cond(Cond::Ne, other);
    }

    pub(super) fn emit_float_op(
        &mut self,
        ins: Float,
        insns: &[CompiledInsn],
        index: usize,
        prefix_loads: u32,
        prefix_stores: u32,
    ) {
        let (pc, completed) = (insns[index].pc, index as u32);
        if !is_inline(ins) {
            self.emit_float_call(ins, pc, completed);
            self.float_ready &= !writes_state(ins.op);
            self.float_constants = false;
            return;
        }
        debug_assert!(self.deferred_cr.is_none());
        self.nzcv_cr = None;
        let (call, resume, abort) = (self.a.label(), self.a.label(), self.a.label());
        let dirty_gprs = self.gpr.dirty_snapshot();
        let recheck = (!self.float_ready).then(|| {
            self.emit_float_guard(call);
            let label = self.a.label();
            self.stubs.push(ColdStub::SideExit {
                label,
                branch_pc: pc,
                completed: completed + 1,
                prefix_loads,
                prefix_stores,
                target: Some(pc.wrapping_add(4)),
                dirty_gprs: dirty_gprs.clone(),
                deferred_cr: None,
            });
            label
        });
        self.float_ready = true;

        use FloatOp::*;
        match ins.op {
            Move | Neg | Abs | Nabs | Select | Merge(..) => self.emit_float_bits(ins),
            Compare { lane, .. } => self.emit_float_compare(ins, lane, call),
            Convert(_) => self.emit_float_truncate(ins, call),
            _ => {
                let dead = result_status_is_dead(&insns[index + 1..]);
                self.emit_arithmetic(ins, dead, resume, call);
            }
        }
        self.a.bind(resume);
        let live_regs = self.gpr.live_regs();
        self.stubs.push(ColdStub::FloatCall(FloatCall {
            label: call,
            resume,
            abort,
            recheck,
            ins,
            constants: self.float_constants,
            live_regs,
        }));
        self.stubs.push(ColdStub::Abort {
            label: abort,
            pc,
            completed,
            dirty_gprs,
        });
    }

    fn emit_float_bits(&mut self, ins: Float) {
        use FloatOp::*;
        let pair = ins.precision == Precision::Pair;
        let load = |c: &mut Self, vd, reg| {
            if pair {
                c.load_pair(vd, reg);
            } else {
                c.load_lane(vd, reg, 0);
            }
        };
        match ins.op {
            Merge(first, second) => {
                self.a.ldr64_uoff(T0, M_REG, self.fpr_off(ins.a, first));
                self.a.ldr64_uoff(T1, M_REG, self.fpr_off(ins.b, second));
                self.a.str64_uoff(T0, M_REG, self.fpr_off(ins.dst, 0));
                self.a.str64_uoff(T1, M_REG, self.fpr_off(ins.dst, 1));
                return;
            }
            Select => {
                load(self, VA, ins.a);
                load(self, VB, ins.b);
                load(self, VC, ins.c);
                self.a.simd(op::FCMGE0_2D, VA, VA, 0);
                self.a.simd(op::BSL, VA, VC, VB);
            }
            _ => {
                load(self, VA, ins.b);
                if matches!(ins.op, Abs | Nabs) {
                    self.a.simd(op::FABS_2D, VA, VA, 0);
                }
                if matches!(ins.op, Neg | Nabs) {
                    self.a.simd(op::FNEG_2D, VA, VA, 0);
                }
            }
        }
        let at = self.fpr_off(ins.dst, 0);
        if pair {
            self.a.simd_memory(op::STR_Q, VA, M_REG, at, 16);
        } else {
            self.a.simd_memory(op::STR_D, VA, M_REG, at, 8);
        }
    }

    fn emit_float_compare(&mut self, ins: Float, lane: u8, call: Label) {
        self.load_lane(VA, ins.a, lane);
        self.load_lane(VB, ins.b, lane);
        self.a.simd(op::FCMP_D, 0, VA, VB);
        self.a.b_cond(Cond::Vs, call);
        self.a.mov_imm32(T5, 8);
        self.a.mov_imm32(T6, 4);
        self.a.csel32(T5, T5, T6, Cond::Lt);
        self.a.mov_imm32(T6, 2);
        self.a.csel32(T5, T6, T5, Cond::Eq);
        self.a.ldr32_uoff(T7, M_REG, self.lay.cr);
        self.a.bfi32(T7, T5, 28 - u32::from(ins.dst >> 2) * 4, 4);
        self.a.str32_uoff(T7, M_REG, self.lay.cr);
        self.a.ldr32_uoff(T7, M_REG, self.lay.fpscr);
        self.a.bfi32(T7, T5, RESULT_LSB, 4);
        self.a.str32_uoff(T7, M_REG, self.lay.fpscr);
    }

    /// `fctiwz` of a value whose magnitude is below 2^31.
    fn emit_float_truncate(&mut self, ins: Float, call: Label) {
        self.load_lane(VA, ins.b, 0);
        self.a.simd(op::FABS_D, VB, VA, 0);
        self.a.simd(op::FMOV_X_D, T5, VB, 0);
        self.a.mov_imm64(T6, (-f64::from(i32::MIN)).to_bits());
        self.a.cmp64(T5, T6);
        self.a.b_cond(Cond::Cs, call);
        self.a.simd(op::FCVTZS_W_D, T5, VA, 0);
        self.a.simd(op::FRINTZ_D, VB, VA, 0);
        self.a.simd(op::FCMP_D, 0, VB, VA);
        self.a.cset32(T6, Cond::Ne);
        self.a.ldr32_uoff(T7, M_REG, self.lay.fpscr);
        self.a.bfi32(T7, T6, RESULT_LSB + FI_BIT, 2);
        self.a.str32_uoff(T7, M_REG, self.lay.fpscr);
        self.a.mov_imm64(T6, 0xfff8 << 48);
        self.a.orr64(T5, T5, T6);
        self.a.str64_uoff(T5, M_REG, self.fpr_off(ins.dst, 0));
    }

    fn emit_arithmetic(&mut self, ins: Float, dead: bool, resume: Label, call: Label) {
        if !self.float_constants {
            self.emit_float_constants();
            self.float_constants = true;
        }
        self.emit_wide(ins);
        self.a.simd(op::FCVTN_2S, ROUNDED, WIDE, 0);
        self.a.simd(op::FCVTL_2D, ROUNDED, ROUNDED, 0);
        self.emit_in_range(V5);
        // Move the bits binary32 drops to the top.
        if dead {
            self.a.simd(op::SHL_2D_35, V6, WIDE, 0);
            self.a.simd(op::CMEQ_2D, V6, V6, VSIGN);
        } else {
            self.a.simd(op::SHL_2D_36, V6, WIDE, 0);
            self.a.simd(op::CMEQ0_2D, V6, V6, 0);
        }
        self.a.simd(op::BIC, V5, V5, V6);
        let exact = self.a.label();
        if dead {
            self.emit_all_lanes(V5, exact);
        } else {
            self.a.simd(op::FACGT_2D, V6, ROUNDED, WIDE);
            self.a.simd(op::UZP1_4S, V5, V5, V6);
            self.a.simd(op::XTN_4H, V5, V5, 0);
            self.a.simd(op::FMOV_X_D, T7, V5, 0);
            self.a.cmn32_imm(T7, 1);
            self.a.b_cond(Cond::Ne, exact);
        }
        self.emit_store_rounded(ins);
        if !dead {
            // Inexact in every lane; FR if any lane was rounded up. The result is normal.
            self.a.lsr64_imm(T7, T7, 32);
            self.a.cmp32_imm(T7, 0);
            self.a.cset32(T7, Cond::Ne);
            self.a.simd(op::FMOV_X_D, T6, ROUNDED, 0);
            self.a.lsr64_imm(T6, T6, 63);
            self.a.orr32_shifted(T6, T6, T7, Shift::Lsl, FR_BIT - 2);
            self.a.lsl32_imm(T6, T6, 2);
            self.a.add32_imm(T6, T6, (1 << FI_BIT) + 4);
            self.emit_result_status();
        }
        self.stubs.push(ColdStub::FloatExact(FloatExact {
            label: exact,
            resume,
            call,
            ins,
            dead,
        }));
    }

    /// The operation in binary64, before the negation of `fnmadd` and `fnmsub`. Leaves the
    /// operands in `VA`, `VB` and `VC`, those of a scalar operation in lane 0.
    fn emit_wide(&mut self, ins: Float) {
        use FloatOp::*;
        let uses_a = ins.op != Round;
        let uses_b = !matches!(ins.op, Mul | MulScalar(_));
        let uses_c = matches!(
            ins.op,
            Mul | MulScalar(_) | Madd | Msub | Nmadd | Nmsub | MaddScalar(_)
        );
        let subtract = matches!(ins.op, Msub | Nmsub);
        if paired(ins) {
            if uses_a {
                self.load_pair(VA, ins.a);
            }
            if uses_b {
                self.load_pair(VB, ins.b);
            }
            if uses_c {
                self.load_pair(VC, ins.c);
            }
            match ins.op {
                Add => self.a.simd(op::FADD_2D, WIDE, VA, VB),
                Sub => self.a.simd(op::FSUB_2D, WIDE, VA, VB),
                Div => self.a.simd(op::FDIV_2D, WIDE, VA, VB),
                Mul => self.a.simd(op::FMUL_2D, WIDE, VA, VC),
                MulScalar(0) => self.a.simd(op::FMUL_2D_LANE0, WIDE, VA, VC),
                MulScalar(_) => self.a.simd(op::FMUL_2D_LANE1, WIDE, VA, VC),
                _ => {
                    if subtract {
                        self.a.simd(op::FNEG_2D, WIDE, VB, 0);
                    } else {
                        self.a.simd(op::ORR, WIDE, VB, VB);
                    }
                    let fused = match ins.op {
                        MaddScalar(0) => op::FMLA_2D_LANE0,
                        MaddScalar(_) => op::FMLA_2D_LANE1,
                        _ => op::FMLA_2D,
                    };
                    self.a.simd(fused, WIDE, VA, VC);
                }
            }
            return;
        }
        if uses_a {
            self.load_lane(VA, ins.a, 0);
        }
        if uses_b {
            self.load_lane(VB, ins.b, u8::from(matches!(ins.op, Sum(_))));
        }
        if uses_c {
            self.load_lane(VC, ins.c, 0);
        }
        let addend = u32::from(VB) << 10;
        match ins.op {
            Add | Sum(_) => self.a.simd(op::FADD_D, WIDE, VA, VB),
            Sub => self.a.simd(op::FSUB_D, WIDE, VA, VB),
            Div => self.a.simd(op::FDIV_D, WIDE, VA, VB),
            Mul => self.a.simd(op::FMUL_D, WIDE, VA, VC),
            Round => {
                self.a.simd(op::DUP_2D_LANE0, WIDE, VB, 0);
                return;
            }
            _ if subtract => self.a.simd(op::FNMSUB_D | addend, WIDE, VA, VC),
            _ => self.a.simd(op::FMADD_D | addend, WIDE, VA, VC),
        }
        self.a.simd(op::DUP_2D_LANE0, WIDE, WIDE, 0);
    }

    /// The lanes whose result is a normal binary32 value away from both ends of the range.
    fn emit_in_range(&mut self, vd: u8) {
        self.a.simd(op::FACGE_2D, vd, ROUNDED, VMIN);
        self.a.simd(op::FACGT_2D, V6, VMAX, ROUNDED);
        self.a.simd(op::AND, vd, vd, V6);
    }

    /// Go to `other` unless `mask` is set in both lanes.
    fn emit_all_lanes(&mut self, mask: u8, other: Label) {
        self.a.simd(op::UMINP_4S, mask, mask, mask);
        self.a.simd(op::FMOV_X_D, T7, mask, 0);
        self.a.cmn64_imm(T7, 1);
        self.a.b_cond(Cond::Ne, other);
    }

    fn emit_store_rounded(&mut self, ins: Float) {
        use FloatOp::*;
        if matches!(ins.op, Nmadd | Nmsub) {
            self.a.simd(op::FNEG_2D, ROUNDED, ROUNDED, 0);
        }
        let mut result = ROUNDED;
        if let Sum(lane) = ins.op {
            // The other lane is a copy of C's.
            self.load_pair(VC, ins.c);
            let insert = if lane == 0 {
                op::INS_D0_D0
            } else {
                op::INS_D1_D1
            };
            self.a.simd(insert, VC, ROUNDED, 0);
            result = VC;
        }
        let at = self.fpr_off(ins.dst, 0);
        self.a.simd_memory(op::STR_Q, result, M_REG, at, 16);
    }

    /// Put `T6` into `FPSCR[FR, FI, FPRF]`.
    fn emit_result_status(&mut self) {
        self.a.ldr32_uoff(T5, M_REG, self.lay.fpscr);
        self.a.bfi32(T5, T6, RESULT_LSB, RESULT_BITS);
        self.a.str32_uoff(T5, M_REG, self.lay.fpscr);
    }

    /// `vd` = `sum` - (`a` + `b`) is zero, for `sum` = `a` + `b` rounded (Knuth's TwoSum).
    fn emit_sum_is_exact(&mut self, vd: u8, a: u8, b: u8) {
        self.a.simd(op::FSUB_2D, V22, WIDE, a);
        self.a.simd(op::FSUB_2D, V23, WIDE, V22);
        self.a.simd(op::FSUB_2D, V23, a, V23);
        self.a.simd(op::FSUB_2D, V22, b, V22);
        self.a.simd(op::FADD_2D, vd, V22, V23);
        self.a.simd(op::FCMEQ0_2D, vd, vd, 0);
    }

    /// Clear the lanes of `exact` where `magnitude` is too small for its residual to tell and
    /// no factor is zero.
    fn emit_trust_residual(&mut self, exact: u8, magnitude: u8, factors: &[u8]) {
        self.splat(V20, TINY_BITS);
        self.a.simd(op::FACGT_2D, V20, V20, magnitude);
        for &factor in factors {
            self.a.simd(op::FCMEQ0_2D, V22, factor, 0);
            self.a.simd(op::BIC, V20, V20, V22);
        }
        self.a.simd(op::BIC, exact, exact, V20);
    }

    pub(super) fn emit_float_exact(&mut self, stub: FloatExact) {
        use FloatOp::*;
        let FloatExact {
            label,
            resume,
            call,
            ins,
            dead,
        } = stub;
        self.a.bind(label);
        if !paired(ins) {
            for v in [VA, VB, VC] {
                self.a.simd(op::DUP_2D_LANE0, v, v, 0);
            }
        }
        match ins.op {
            MulScalar(0) | MaddScalar(0) => self.a.simd(op::DUP_2D_LANE0, VC, VC, 0),
            MulScalar(_) | MaddScalar(_) => self.a.simd(op::DUP_2D_LANE1, VC, VC, 0),
            Sub | Msub | Nmsub => self.a.simd(op::FNEG_2D, VB, VB, 0),
            _ => {}
        }
        // The lanes whose binary64 value is exact.
        let exact = V19;
        match ins.op {
            Add | Sub | Sum(_) => self.emit_sum_is_exact(exact, VA, VB),
            Mul | MulScalar(_) => {
                self.a.simd(op::ORR, exact, WIDE, WIDE);
                self.a.simd(op::FMLS_2D, exact, VA, VC);
                self.a.simd(op::FCMEQ0_2D, exact, exact, 0);
                self.emit_trust_residual(exact, WIDE, &[VA, VC]);
            }
            Div => {
                self.a.simd(op::ORR, exact, VA, VA);
                self.a.simd(op::FMLS_2D, exact, WIDE, VB);
                self.a.simd(op::FCMEQ0_2D, exact, exact, 0);
                self.emit_trust_residual(exact, VA, &[VA]);
            }
            Round => self.a.simd(op::FCMEQ_2D, exact, WIDE, WIDE),
            _ => {
                // The product first, then its sum with B.
                self.a.simd(op::FMUL_2D, V21, VA, VC);
                self.emit_sum_is_exact(exact, V21, VB);
                self.a.simd(op::ORR, V22, V21, V21);
                self.a.simd(op::FMLS_2D, V22, VA, VC);
                self.a.simd(op::FCMEQ0_2D, V22, V22, 0);
                self.a.simd(op::AND, exact, exact, V22);
                self.emit_trust_residual(exact, V21, &[VA, VC]);
            }
        }
        // Every lane needs a normal or zero result, and its dropped bits must tell how it was
        // rounded or its binary64 value must be exact.
        self.emit_in_range(V5);
        self.a.simd(op::FCMEQ0_2D, V6, WIDE, 0);
        self.a.simd(op::ORR, V5, V5, V6);
        self.a.simd(op::SHL_2D_36, V6, WIDE, 0);
        self.a.simd(op::CMEQ0_2D, V6, V6, 0);
        self.a.simd(op::BIC, V6, V6, exact);
        self.a.simd(op::BIC, V5, V5, V6);
        self.emit_all_lanes(V5, call);
        if !dead {
            self.a.simd(op::FCMEQ_2D, V5, ROUNDED, WIDE);
            self.a.simd(op::FACGT_2D, V6, ROUNDED, WIDE);
            self.a.simd(op::UZP1_4S, V5, V5, V6);
            self.a.simd(op::XTN_4H, V5, V5, 0);
        }
        self.emit_store_rounded(ins);
        if !dead {
            // FPRF by the sign, for a zero and for a normal result.
            self.a.simd(op::FMOV_X_D, T5, ROUNDED, 0);
            self.a.lsr64_imm(T6, T5, 63);
            self.a.lsl32_imm(T0, T6, 4);
            self.a.add32_imm(T0, T0, 2);
            self.a.lsl32_imm(T6, T6, 2);
            self.a.add32_imm(T6, T6, 4);
            self.a.add64(T5, T5, T5);
            self.a.cmp64(T5, ZR);
            self.a.csel32(T6, T0, T6, Cond::Eq);
            self.a.simd(op::FMOV_X_D, T7, V5, 0);
            self.a.cmn32_imm(T7, 1);
            self.a.cset32(T0, Cond::Ne);
            self.a.orr32_shifted(T6, T6, T0, Shift::Lsl, FI_BIT);
            self.a.lsr64_imm(T7, T7, 32);
            self.a.cmp32_imm(T7, 0);
            self.a.cset32(T0, Cond::Ne);
            self.a.orr32_shifted(T6, T6, T0, Shift::Lsl, FR_BIT);
            self.emit_result_status();
        }
        self.a.b(resume);
    }

    fn emit_float_helper(&mut self, ins: Float, live_regs: &[u8], abort: Label) {
        self.emit_save_call_frame(live_regs);
        self.a.mov64(X0, M_REG);
        self.a.mov_imm64(X1, pack_float(ins));
        self.a.mov_imm64(X16, self.helpers.float_op as u64);
        self.a.blr(X16);
        self.a.mov32(T5, X0);
        self.emit_restore_call_frame_and_reload_mask(live_regs);
        self.a.cbz32(T5, abort);
    }

    pub(super) fn emit_float_call_stub(&mut self, stub: FloatCall) {
        self.a.bind(stub.label);
        self.emit_float_helper(stub.ins, &stub.live_regs, stub.abort);
        if let Some(leave) = stub.recheck {
            self.emit_float_guard(leave);
        }
        if stub.constants {
            self.emit_float_constants();
        }
        self.a.b(stub.resume);
    }

    /// An operation the evaluator always does.
    fn emit_float_call(&mut self, ins: Float, pc: u32, completed: u32) {
        debug_assert!(self.deferred_cr.is_none());
        self.nzcv_cr = None;
        let live_regs = self.gpr.live_regs();
        let dirty_gprs = self.gpr.dirty_snapshot();
        let abort = self.a.label();
        self.emit_float_helper(ins, &live_regs, abort);
        self.stubs.push(ColdStub::Abort {
            label: abort,
            pc,
            completed,
            dirty_gprs,
        });
    }
}
