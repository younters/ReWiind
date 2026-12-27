//! Floating-point and quantized loads and stores without a call: RAM in place, found as the
//! integer accesses find it, and the quantization the block was compiled under. Values are
//! converted as `ppc::widen_single`, `narrow_single` and the quantized transfers do; NaNs,
//! singles that `stfs` denormalizes, unaligned floats and any other
//! quantization go to the helper, as does what `elsewhere` cannot do.

use super::float::op;
use super::*;
use ppc::{HID2_PSE, MSR_FP};

const V0: u8 = 0;
const V1: u8 = 1;
const V2: u8 = 2;
/// The value on its way to or from memory.
const RAW: u8 = T5;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Double,
    Single,
    /// The low word of the register, as `stfiwx` stores it.
    Integer,
    Quantized {
        gqr: u8,
        single: bool,
        /// Type and scale; the type is 0 or 4 to 7.
        control: u32,
    },
}

impl Format {
    fn width(self) -> u8 {
        match self {
            Self::Double => 8,
            Self::Single | Self::Integer => 4,
            Self::Quantized {
                single, control, ..
            } => {
                let lane = match control & 7 {
                    0 => 4,
                    4 | 6 => 1,
                    _ => 2,
                };
                if single { lane } else { 2 * lane }
            }
        }
    }

    fn aligned(self) -> bool {
        !matches!(self, Self::Quantized { control, .. } if control & 7 != 0)
    }
}

/// An access in one of the two ways that need the slow part: through the page table, or by the
/// helper that does every access.
pub(super) struct FloatMemory {
    page: Label,
    direct: Label,
    /// The load alone, from `T6` bytes past the start of MEM1 in host memory.
    plain: Label,
    call: Label,
    resume: Label,
    abort: Label,
    leave: Label,
    completed: u32,
    transfer: Transfer,
    width: u8,
    constants: bool,
    live_regs: Vec<u8>,
}

impl Lowerer {
    pub(super) fn emit_float_memory(&mut self, transfer: Transfer, pc: u32, completed: u32) {
        let store = transfer.store;
        let format = match transfer.kind {
            TransferKind::Float(8) => Some(Format::Double),
            TransferKind::Float(_) => Some(Format::Single),
            TransferKind::FloatInteger => Some(Format::Integer),
            TransferKind::Quantized { gqr, single } => {
                let control = self.gqrs[usize::from(gqr & 7)] >> if store { 0 } else { 16 };
                matches!(control & 7, 0 | 4..=7).then_some(Format::Quantized {
                    gqr: gqr & 7,
                    single,
                    control: control & if control & 7 == 0 { 7 } else { 0x3f07 },
                })
            }
            _ => unreachable!("not a floating-point transfer"),
        };
        let live_regs = self.gpr.live_regs();
        let dirty_gprs = self.gpr.dirty_snapshot();
        let (page, direct, plain, call, resume, abort, leave) = (
            self.a.label(),
            self.a.label(),
            self.a.label(),
            self.a.label(),
            self.a.label(),
            self.a.label(),
            self.a.label(),
        );
        if let Some(format) = format {
            self.emit_units_guard(format, store, call);
            if format.aligned() {
                self.a.tst32_imm(T4, 3);
                self.a.b_cond(Cond::Ne, call);
            }
            let width = format.width();
            if store {
                self.emit_float_to_raw(transfer.register, format, call);
                self.emit_store_offset(width, page);
                self.a.bind(direct);
                emit_store_bytes(&mut self.a, RAW, width, MEM1_REG, T6);
                self.emit_store_marks(width, resume, &live_regs);
            } else {
                self.emit_load_offset(width, page);
                self.a.bind(direct);
                self.emit_copy_check(call);
                self.a.bind(plain);
                self.emit_raw_to_float(transfer.register, format, call);
            }
        } else {
            self.a.b(call);
        }
        self.a.bind(resume);
        if transfer.update {
            let base = transfer
                .address
                .base
                .expect("update transfer always has a base register");
            self.gpr_store_from(base, T4);
        }
        self.stubs.push(ColdStub::FloatMemory(FloatMemory {
            page,
            direct,
            plain,
            call,
            resume,
            abort,
            leave,
            completed,
            transfer,
            width: format.map_or(0, Format::width),
            constants: self.float_constants,
            live_regs,
        }));
        if store {
            self.stubs.push(ColdStub::Leave {
                label: leave,
                pc,
                completed,
                base: transfer.address.base.filter(|_| transfer.update),
                dirty_gprs: dirty_gprs.clone(),
            });
        }
        self.stubs.push(ColdStub::Abort {
            label: abort,
            pc,
            completed,
            dirty_gprs,
        });
    }

    /// Go to `call` unless the units the access needs are on and its quantization is still the
    /// one compiled for. The helper refuses an access whose unit is off, so what is checked
    /// here holds for the rest of the block, but for a `lfs` without paired singles.
    fn emit_units_guard(&mut self, format: Format, store: bool, call: Label) {
        if !self.float_ready && !self.float_on {
            self.a.ldr32_uoff(T0, M_REG, self.lay.msr);
            self.a.tst32_imm(T0, MSR_FP);
            self.a.b_cond(Cond::Eq, call);
            self.float_on = true;
        }
        let quantized = matches!(format, Format::Quantized { .. });
        if (quantized || format == Format::Single && !store) && !self.float_ready && !self.pairs_on
        {
            self.a.ldr32_uoff(T0, M_REG, self.lay.spr + 4 * 920);
            self.a.tst32_imm(T0, HID2_PSE);
            self.a.b_cond(Cond::Eq, call);
            self.pairs_on = quantized;
        }
        if let Format::Quantized { gqr, control, .. } = format {
            self.a
                .ldr32_uoff(T0, M_REG, self.lay.spr + 4 * (912 + u32::from(gqr)));
            let shift = if store { 0 } else { 16 };
            if control == 0 {
                self.a.tst32_imm(T0, 7 << shift);
            } else {
                self.a.mov_imm32(T1, 0x3f07 << shift);
                self.a.and32(T0, T0, T1);
                self.a.mov_imm32(T1, control << shift);
                self.a.cmp32(T0, T1);
            }
            self.a.b_cond(Cond::Ne, call);
        }
    }

    /// Two to the scale of `control`, or its inverse for a load, in both lanes of `V2`; nothing
    /// for a factor of one.
    fn emit_scale(&mut self, control: u32, store: bool) -> bool {
        let scale = ((control << 18) as i32) >> 26;
        if scale != 0 {
            let exponent = if store { 1023 + scale } else { 1023 - scale };
            self.a.mov_imm64(T0, (exponent as u64) << 52);
            self.a.simd(op::DUP_2D_X, V2, T0, 0);
        }
        scale != 0
    }

    /// Put the bytes to store for `register` into `RAW`, first byte lowest.
    fn emit_float_to_raw(&mut self, register: u8, format: Format, call: Label) {
        match format {
            Format::Double => {
                self.a.ldr64_uoff(RAW, M_REG, self.fpr_off(register, 0));
                self.a.rev64(RAW, RAW);
            }
            Format::Integer => {
                self.a.ldr32_uoff(RAW, M_REG, self.fpr_off(register, 0));
                self.a.rev32(RAW, RAW);
            }
            Format::Single => {
                self.a.ldr64_uoff(T6, M_REG, self.fpr_off(register, 0));
                self.a.lsr64_imm(RAW, T6, 32);
                // Exponents 874 to 896 make a denormal single.
                self.a.ubfx32(T7, RAW, 20, 11);
                self.a.sub32_imm(T7, T7, 874);
                self.a.cmp32_imm(T7, 896 - 874);
                self.a.b_cond(Cond::Ls, call);
                self.a.lsr64_imm(T6, T6, 29);
                self.a.bfi32(RAW, T6, 0, 30);
                self.a.rev32(RAW, RAW);
            }
            Format::Quantized { control: 0, .. } => {
                self.load_pair(V0, register);
                self.a.simd(op::FCVTN_2S, V0, V0, 0);
                self.a.simd(op::FCMEQ_2S, V1, V0, V0);
                self.emit_no_nan(V1, format, call);
                self.a.simd(op::FMOV_X_D, RAW, V0, 0);
                self.a.rev32_64(RAW, RAW);
            }
            Format::Quantized { control, .. } => {
                self.load_pair(V0, register);
                self.a.simd(op::FCMEQ_2D, V1, V0, V0);
                self.a.simd(op::XTN_2S, V1, V1, 0);
                self.emit_no_nan(V1, format, call);
                if self.emit_scale(control, true) {
                    self.a.simd(op::FMUL_2D, V0, V0, V2);
                }
                // Toward zero, then to the lane's range; each step saturates.
                self.a.simd(op::FCVTZS_2D, V0, V0, 0);
                self.a.simd(op::SQXTN_2S, V0, V0, 0);
                let narrow = if control & 7 == 5 {
                    op::SQXTUN_4H
                } else {
                    op::SQXTN_4H
                };
                self.a.simd(narrow, V0, V0, 0);
                match control & 7 {
                    4 => self.a.simd(op::SQXTUN_8B, V0, V0, 0),
                    6 => self.a.simd(op::SQXTN_8B, V0, V0, 0),
                    _ => {}
                }
                self.a.simd(op::FMOV_X_D, RAW, V0, 0);
                if control & 1 != 0 {
                    self.a.rev16_32(RAW, RAW);
                }
            }
        }
    }

    /// Go to `call` if a lane the access uses is a NaN, by a comparison of the two 32-bit lanes
    /// with themselves.
    fn emit_no_nan(&mut self, equal: u8, format: Format, call: Label) {
        self.a.simd(op::FMOV_X_D, T7, equal, 0);
        if matches!(format, Format::Quantized { single: true, .. }) {
            self.a.cmn32_imm(T7, 1);
        } else {
            self.a.cmn64_imm(T7, 1);
        }
        self.a.b_cond(Cond::Ne, call);
    }

    /// Load from MEM1 at `T6` and convert into `register`, which changes only if the access
    /// does not go to `call`.
    fn emit_raw_to_float(&mut self, register: u8, format: Format, call: Label) {
        match format.width() {
            1 => self.a.ldrb_reg(RAW, MEM1_REG, T6),
            2 => self.a.ldrh_reg(RAW, MEM1_REG, T6),
            4 => self.a.ldr32_reg(RAW, MEM1_REG, T6),
            _ => self.a.ldr64_reg(RAW, MEM1_REG, T6),
        }
        let at = self.fpr_off(register, 0);
        let single = match format {
            Format::Double => {
                self.a.rev64(RAW, RAW);
                self.a.str64_uoff(RAW, M_REG, at);
                return;
            }
            Format::Integer => unreachable!("stfiwx only stores"),
            Format::Single | Format::Quantized { control: 0, .. } => {
                self.a.rev32_64(RAW, RAW);
                self.a.simd(op::FMOV_D_X, V0, RAW, 0);
                self.a.simd(op::FCMEQ_2S, V1, V0, V0);
                self.emit_no_nan(V1, format, call);
                self.a.simd(op::FCVTL_2D, V0, V0, 0);
                if format == Format::Single {
                    self.a.simd(op::DUP_2D_LANE0, V0, V0, 0);
                }
                matches!(format, Format::Quantized { single: true, .. })
            }
            Format::Quantized {
                single, control, ..
            } => {
                let signed = control & 2 != 0;
                let pick = |yes, no| if signed { yes } else { no };
                if control & 1 != 0 {
                    self.a.rev16_32(RAW, RAW);
                }
                self.a.simd(op::FMOV_D_X, V0, RAW, 0);
                if control & 1 == 0 {
                    self.a.simd(pick(op::SXTL_8H, op::UXTL_8H), V0, V0, 0);
                }
                self.a.simd(pick(op::SXTL_4S, op::UXTL_4S), V0, V0, 0);
                self.a.simd(pick(op::SXTL_2D, op::UXTL_2D), V0, V0, 0);
                self.a.simd(op::SCVTF_2D, V0, V0, 0);
                if self.emit_scale(control, false) {
                    self.a.simd(op::FMUL_2D, V0, V0, V2);
                }
                single
            }
        };
        if single {
            self.a.simd(op::FMOV_2D_ONE, V1, 0, 0);
            self.a.simd(op::INS_D1_D1, V0, V1, 0);
        }
        self.a.simd_memory(op::STR_Q, V0, M_REG, at, 16);
    }

    pub(super) fn emit_float_memory_stub(&mut self, stub: FloatMemory) {
        let FloatMemory {
            page,
            direct,
            plain,
            call,
            resume,
            abort,
            leave,
            completed,
            transfer,
            width,
            constants,
            live_regs,
        } = stub;
        let store = transfer.store;
        self.a.bind(page);
        if self.page_lookup && width != 0 {
            let mapped = if store {
                1
            } else {
                self.lay.checked_read1.trailing_zeros()
            };
            let other = self.a.label();
            self.a.tbz(MASK_REG, mapped, other);
            self.emit_direct_page(width, store, other);
            self.a.b(direct);
            self.a.bind(other);
        }
        if width != 0 {
            self.emit_elsewhere(width, store, if store { resume } else { plain });
        }
        self.a.bind(call);
        let (helper, flags) = match transfer.kind {
            TransferKind::Quantized { gqr, single } => (
                self.helpers.psq_transfer as u64,
                u32::from(gqr & 7) | (u32::from(single) << 3) | (u32::from(store) << 4),
            ),
            kind => {
                let (width, integer) = match kind {
                    TransferKind::Float(width) => (u32::from(width), 0),
                    _ => (4, 1),
                };
                (
                    self.helpers.float_transfer as u64,
                    width | (u32::from(store) << 8) | (integer << 16),
                )
            }
        };
        self.emit_save_call_frame(&live_regs);
        self.a.mov64(X0, M_REG);
        self.a.mov32(X1, T4);
        self.a.mov_imm32(X2, u32::from(transfer.register));
        self.a.mov_imm32(X3, flags);
        self.emit_instructions_before(X4, completed);
        self.a.mov_imm64(X16, helper);
        self.a.blr(X16);
        self.a.mov32(T5, X0);
        self.emit_restore_call_frame_and_reload_mask(&live_regs);
        self.a.cbz32(T5, abort);
        if store {
            self.a.tbnz(T5, 1, leave);
        }
        if constants {
            self.emit_float_constants();
        }
        self.a.b(resume);
    }
}
