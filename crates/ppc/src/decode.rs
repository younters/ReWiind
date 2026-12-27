use crate::*;
use ppc750cl::{Ins, Opcode::*};

fn signed(word: u32, bits: u32) -> i32 {
    ((word << (32 - bits)) as i32) >> (32 - bits)
}

/// Whether no instruction has this encoding: an unused primary opcode, or an extended opcode
/// with no instruction. Spec 05 section 3.1 item 1 rejects candidate code that reaches one.
pub fn never_valid(word: u32) -> bool {
    Ins::new(word).op == Illegal
}

/// The cache model treats these as the same probe. Reports retain the decoded operation.
pub fn is_data_cache_flush(word: u32) -> bool {
    Ins::new(word).op == Dcbf
}

/// The basic mnemonic of the instruction `word` encodes, for reports.
pub fn mnemonic(word: u32) -> &'static str {
    Ins::new(word).basic().mnemonic
}

pub fn lower(word: u32) -> Op {
    let ins = Ins::new(word);
    let t = ((word >> 21) & 31) as u8;
    let a = ((word >> 16) & 31) as u8;
    let b = ((word >> 11) & 31) as u8;
    let c = ((word >> 6) & 31) as u8;
    let rc = word & 1 != 0;
    let oe = word & 0x400 != 0;
    let imm = Value::Imm(word & 0xffff);
    let si = Value::Imm(signed(word, 16) as u32);
    let ra = Value::Reg(a);
    let rb = Value::Reg(b);
    let rs = Value::Reg(t);
    let zero = Value::Imm(0);
    let base = (a != 0).then_some(a);
    let indexed = Address { base, offset: rb };
    let arithmetic = |op, dst, a, b, carry_in, carry_out, overflow, record| {
        Op::Assign(Assign {
            op,
            dst,
            a,
            b,
            carry_in,
            carry_out,
            overflow,
            record,
        })
    };
    let plain = |op, dst, a, b, record| arithmetic(op, dst, a, b, false, false, false, record);
    let logical = |op| plain(op, a, rs, rb, rc);
    let mem = |kind, store: bool, update, offset| {
        let floating = matches!(
            kind,
            TransferKind::Float(_) | TransferKind::Quantized { .. } | TransferKind::FloatInteger
        );
        if update && (base.is_none() || !store && !floating && a == t) {
            Op::Illegal
        } else {
            Op::Memory(Transfer {
                kind,
                address: Address { base, offset },
                register: t,
                store,
                update,
            })
        }
    };
    let cache = |kind| Op::Cache {
        kind,
        address: indexed,
    };
    let special = |special, write| Op::Special {
        reg: t,
        special,
        write,
    };
    let fp = |op, precision| {
        Op::Float(Float {
            op,
            precision,
            dst: t,
            a,
            b,
            c,
            record: rc,
        })
    };
    let cr_bit = |table| Op::CrBit {
        dst: t,
        a,
        b,
        table,
    };
    let spr = u16::from(a) | u16::from(b) << 5;
    match ins.op {
        Illegal => Op::Illegal,
        Addi | Addis => plain(
            Alu::Add,
            t,
            base.map_or(zero, Value::Reg),
            if ins.op == Addis {
                Value::Imm(word << 16)
            } else {
                si
            },
            false,
        ),
        Addic | Addic_ => arithmetic(Alu::Add, t, ra, si, false, true, false, ins.op == Addic_),
        Subfic => arithmetic(Alu::Sub, t, ra, si, false, true, false, false),
        Mulli => plain(Alu::Mul, t, ra, si, false),
        Add | Addc | Adde | Addme | Addze => arithmetic(
            Alu::Add,
            t,
            ra,
            match ins.op {
                Addme => Value::Imm(u32::MAX),
                Addze => zero,
                _ => rb,
            },
            matches!(ins.op, Adde | Addme | Addze),
            ins.op != Add,
            oe,
            rc,
        ),
        Subf | Subfc | Subfe | Subfme | Subfze | Neg => arithmetic(
            Alu::Sub,
            t,
            ra,
            match ins.op {
                Subfme => Value::Imm(u32::MAX),
                Subfze | Neg => zero,
                _ => rb,
            },
            matches!(ins.op, Subfe | Subfme | Subfze),
            !matches!(ins.op, Subf | Neg),
            oe,
            rc,
        ),
        Mullw | Divw | Divwu => arithmetic(
            match ins.op {
                Mullw => Alu::Mul,
                Divw => Alu::Div,
                _ => Alu::DivUnsigned,
            },
            t,
            ra,
            rb,
            false,
            false,
            oe,
            rc,
        ),
        Mulhw => plain(Alu::MulHigh, t, ra, rb, rc),
        Mulhwu => plain(Alu::MulHighUnsigned, t, ra, rb, rc),
        Ori | Oris | Xori | Xoris | Andi_ | Andis_ => {
            let (op, record) = match ins.op {
                Ori | Oris => (Alu::Or, false),
                Xori | Xoris => (Alu::Xor, false),
                _ => (Alu::And, true),
            };
            plain(
                op,
                a,
                rs,
                if matches!(ins.op, Oris | Xoris | Andis_) {
                    Value::Imm(word << 16)
                } else {
                    imm
                },
                record,
            )
        }
        And => logical(Alu::And),
        Andc => logical(Alu::AndNot),
        Or => logical(Alu::Or),
        Orc => logical(Alu::OrNot),
        Xor => logical(Alu::Xor),
        Eqv => logical(Alu::Eqv),
        Nand => logical(Alu::Nand),
        Nor => logical(Alu::Nor),
        Slw => logical(Alu::Shl),
        Srw => logical(Alu::Shr),
        Sraw | Srawi => arithmetic(
            Alu::Sar,
            a,
            rs,
            if ins.op == Srawi {
                Value::Imm(b.into())
            } else {
                rb
            },
            false,
            true,
            false,
            rc,
        ),
        Extsb => plain(Alu::ExtendByte, a, rs, zero, rc),
        Extsh => plain(Alu::ExtendHalf, a, rs, zero, rc),
        Cntlzw => plain(Alu::LeadingZeros, a, rs, zero, rc),
        Cmp | Cmpl | Cmpi | Cmpli if t & 1 == 0 => Op::Compare {
            field: t >> 2,
            a: ra,
            b: match ins.op {
                Cmpi => si,
                Cmpli => imm,
                _ => rb,
            },
            signed: matches!(ins.op, Cmp | Cmpi),
        },
        Cmp | Cmpl | Cmpi | Cmpli => Op::Illegal,
        Tw | Twi => Op::Trap {
            options: t,
            a: ra,
            b: if ins.op == Tw { rb } else { si },
        },
        Rlwimi | Rlwinm | Rlwnm => {
            let end = ((word >> 1) & 31) as u8;
            let left = u32::MAX >> c;
            let right = u32::MAX << (31 - end);
            let mask = if c <= end { left & right } else { left | right };
            Op::Rotate {
                dst: a,
                src: t,
                shift: if ins.op == Rlwnm {
                    rb
                } else {
                    Value::Imm(b.into())
                },
                mask,
                insert: ins.op == Rlwimi,
                record: rc,
            }
        }
        B | Bc | Bclr | Bcctr => {
            let target = match ins.op {
                Bclr => Target::Link,
                Bcctr if t & 4 == 0 => return Op::Illegal,
                Bcctr => Target::Count,
                _ => {
                    let displacement = signed(word & !3, if ins.op == B { 26 } else { 16 });
                    if word & 2 != 0 {
                        Target::Absolute(displacement as u32)
                    } else {
                        Target::Relative(displacement)
                    }
                }
            };
            Op::Branch(Branch {
                target,
                link: rc,
                options: if ins.op == B { 20 } else { t },
                condition: a,
            })
        }
        Crand => cr_bit(0b1000),
        Crandc => cr_bit(0b0100),
        Creqv => cr_bit(0b1001),
        Crnand => cr_bit(0b0111),
        Crnor => cr_bit(0b0001),
        Cror => cr_bit(0b1110),
        Crorc => cr_bit(0b1101),
        Crxor => cr_bit(0b0110),
        Mcrf => Op::CrField {
            dst: t >> 2,
            src: a >> 2,
        },
        Sc => Op::SystemCall,
        Rfi => Op::ReturnFromInterrupt,
        Sync | Eieio => Op::Noop { supervisor: false },
        Isync => Op::InstructionSync,
        Tlbie | Tlbsync => Op::Noop { supervisor: true },
        Icbi => cache(Cache::InvalidateInstruction),
        Dcbz => cache(Cache::Zero),
        DcbzL => cache(Cache::ZeroLocked),
        Dcbf | Dcbst => cache(Cache::Probe),
        Dcbi => cache(Cache::InvalidateData),
        Dcbt | Dcbtst => cache(Cache::Touch),
        Mfmsr | Mtmsr => special(Special::Msr, ins.op == Mtmsr),
        Mfspr | Mtspr => special(Special::Spr(spr), ins.op == Mtspr),
        Mftb if matches!(spr, 268 | 269) => special(Special::Spr(spr), false),
        Mftb => Op::Illegal,
        Mfsr | Mtsr => special(Special::Segment(a & 15), ins.op == Mtsr),
        Mfsrin | Mtsrin => special(Special::SegmentIndirect(b), ins.op == Mtsrin),
        Mfcr => special(Special::Cr, false),
        Mtcrf => special(Special::CrMask(((word >> 12) & 255) as u8), true),
        Mcrxr => special(Special::XerToCr(t >> 2), false),
        Lwarx => mem(TransferKind::Reserve, false, false, rb),
        Stwcx_ => mem(TransferKind::Conditional, true, false, rb),
        Lmw => mem(TransferKind::Multiple, false, false, si),
        Stmw => mem(TransferKind::Multiple, true, false, si),
        Lswi | Stswi => mem(
            TransferKind::String(Some(if b == 0 { 32 } else { b })),
            ins.op == Stswi,
            false,
            zero,
        ),
        Lswx | Stswx => mem(TransferKind::String(None), ins.op == Stswx, false, rb),
        Lhbrx | Lwbrx => mem(
            TransferKind::Reverse(if ins.op == Lhbrx { 2 } else { 4 }),
            false,
            false,
            rb,
        ),
        Sthbrx | Stwbrx => mem(
            TransferKind::Reverse(if ins.op == Sthbrx { 2 } else { 4 }),
            true,
            false,
            rb,
        ),
        Stfiwx => mem(TransferKind::FloatInteger, true, false, rb),
        Eciwx | Ecowx => Op::Unsupported(ins.basic().mnemonic.to_string()),
        PsqL | PsqLu | PsqSt | PsqStu => mem(
            TransferKind::Quantized {
                gqr: ((word >> 12) & 7) as u8,
                single: word & (1 << 15) != 0,
            },
            matches!(ins.op, PsqSt | PsqStu),
            matches!(ins.op, PsqLu | PsqStu),
            Value::Imm(signed(word, 12) as u32),
        ),
        PsqLx | PsqLux | PsqStx | PsqStux => mem(
            TransferKind::Quantized {
                gqr: ((word >> 7) & 7) as u8,
                single: word & (1 << 10) != 0,
            },
            matches!(ins.op, PsqStx | PsqStux),
            matches!(ins.op, PsqLux | PsqStux),
            rb,
        ),
        Lbz => mem(TransferKind::Unsigned(1), false, false, si),
        Lbzu => mem(TransferKind::Unsigned(1), false, true, si),
        Lbzx => mem(TransferKind::Unsigned(1), false, false, rb),
        Lbzux => mem(TransferKind::Unsigned(1), false, true, rb),
        Lhz => mem(TransferKind::Unsigned(2), false, false, si),
        Lhzu => mem(TransferKind::Unsigned(2), false, true, si),
        Lhzx => mem(TransferKind::Unsigned(2), false, false, rb),
        Lhzux => mem(TransferKind::Unsigned(2), false, true, rb),
        Lha => mem(TransferKind::SignedHalf, false, false, si),
        Lhau => mem(TransferKind::SignedHalf, false, true, si),
        Lhax => mem(TransferKind::SignedHalf, false, false, rb),
        Lhaux => mem(TransferKind::SignedHalf, false, true, rb),
        Lwz => mem(TransferKind::Unsigned(4), false, false, si),
        Lwzu => mem(TransferKind::Unsigned(4), false, true, si),
        Lwzx => mem(TransferKind::Unsigned(4), false, false, rb),
        Lwzux => mem(TransferKind::Unsigned(4), false, true, rb),
        Stb => mem(TransferKind::Unsigned(1), true, false, si),
        Stbu => mem(TransferKind::Unsigned(1), true, true, si),
        Stbx => mem(TransferKind::Unsigned(1), true, false, rb),
        Stbux => mem(TransferKind::Unsigned(1), true, true, rb),
        Sth => mem(TransferKind::Unsigned(2), true, false, si),
        Sthu => mem(TransferKind::Unsigned(2), true, true, si),
        Sthx => mem(TransferKind::Unsigned(2), true, false, rb),
        Sthux => mem(TransferKind::Unsigned(2), true, true, rb),
        Stw => mem(TransferKind::Unsigned(4), true, false, si),
        Stwu => mem(TransferKind::Unsigned(4), true, true, si),
        Stwx => mem(TransferKind::Unsigned(4), true, false, rb),
        Stwux => mem(TransferKind::Unsigned(4), true, true, rb),
        Lfs => mem(TransferKind::Float(4), false, false, si),
        Lfsu => mem(TransferKind::Float(4), false, true, si),
        Lfsx => mem(TransferKind::Float(4), false, false, rb),
        Lfsux => mem(TransferKind::Float(4), false, true, rb),
        Lfd => mem(TransferKind::Float(8), false, false, si),
        Lfdu => mem(TransferKind::Float(8), false, true, si),
        Lfdx => mem(TransferKind::Float(8), false, false, rb),
        Lfdux => mem(TransferKind::Float(8), false, true, rb),
        Stfs => mem(TransferKind::Float(4), true, false, si),
        Stfsu => mem(TransferKind::Float(4), true, true, si),
        Stfsx => mem(TransferKind::Float(4), true, false, rb),
        Stfsux => mem(TransferKind::Float(4), true, true, rb),
        Stfd => mem(TransferKind::Float(8), true, false, si),
        Stfdu => mem(TransferKind::Float(8), true, true, si),
        Stfdx => mem(TransferKind::Float(8), true, false, rb),
        Stfdux => mem(TransferKind::Float(8), true, true, rb),
        Fadd => fp(FloatOp::Add, Precision::Double),
        Fadds => fp(FloatOp::Add, Precision::Single),
        PsAdd => fp(FloatOp::Add, Precision::Pair),
        Fsub => fp(FloatOp::Sub, Precision::Double),
        Fsubs => fp(FloatOp::Sub, Precision::Single),
        PsSub => fp(FloatOp::Sub, Precision::Pair),
        Fmul => fp(FloatOp::Mul, Precision::Double),
        Fmuls => fp(FloatOp::Mul, Precision::Single),
        PsMul => fp(FloatOp::Mul, Precision::Pair),
        Fdiv => fp(FloatOp::Div, Precision::Double),
        Fdivs => fp(FloatOp::Div, Precision::Single),
        PsDiv => fp(FloatOp::Div, Precision::Pair),
        Fmadd => fp(FloatOp::Madd, Precision::Double),
        Fmadds => fp(FloatOp::Madd, Precision::Single),
        PsMadd => fp(FloatOp::Madd, Precision::Pair),
        Fmsub => fp(FloatOp::Msub, Precision::Double),
        Fmsubs => fp(FloatOp::Msub, Precision::Single),
        PsMsub => fp(FloatOp::Msub, Precision::Pair),
        Fnmadd => fp(FloatOp::Nmadd, Precision::Double),
        Fnmadds => fp(FloatOp::Nmadd, Precision::Single),
        PsNmadd => fp(FloatOp::Nmadd, Precision::Pair),
        Fnmsub => fp(FloatOp::Nmsub, Precision::Double),
        Fnmsubs => fp(FloatOp::Nmsub, Precision::Single),
        PsNmsub => fp(FloatOp::Nmsub, Precision::Pair),
        Fabs => fp(FloatOp::Abs, Precision::Double),
        PsAbs => fp(FloatOp::Abs, Precision::Pair),
        Fneg => fp(FloatOp::Neg, Precision::Double),
        PsNeg => fp(FloatOp::Neg, Precision::Pair),
        Fnabs => fp(FloatOp::Nabs, Precision::Double),
        PsNabs => fp(FloatOp::Nabs, Precision::Pair),
        Fmr => fp(FloatOp::Move, Precision::Double),
        PsMr => fp(FloatOp::Move, Precision::Pair),
        Fsel => fp(FloatOp::Select, Precision::Double),
        PsSel => fp(FloatOp::Select, Precision::Pair),
        Frsqrte => fp(FloatOp::ReciprocalSqrt, Precision::Double),
        PsRsqrte => fp(FloatOp::ReciprocalSqrt, Precision::Pair),
        Fres => fp(FloatOp::Reciprocal, Precision::Single),
        PsRes => fp(FloatOp::Reciprocal, Precision::Pair),
        Frsp => fp(FloatOp::Round, Precision::Single),
        Fctiw | Fctiwz => fp(FloatOp::Convert(ins.op == Fctiwz), Precision::Double),
        Fcmpo | Fcmpu | PsCmpo0 | PsCmpo1 | PsCmpu0 | PsCmpu1 => fp(
            FloatOp::Compare {
                ordered: matches!(ins.op, Fcmpo | PsCmpo0 | PsCmpo1),
                lane: u8::from(matches!(ins.op, PsCmpo1 | PsCmpu1)),
            },
            if matches!(ins.op, Fcmpo | Fcmpu) {
                Precision::Double
            } else {
                Precision::Pair
            },
        ),
        PsMerge00 | PsMerge01 | PsMerge10 | PsMerge11 => fp(
            FloatOp::Merge(
                u8::from(matches!(ins.op, PsMerge10 | PsMerge11)),
                u8::from(matches!(ins.op, PsMerge01 | PsMerge11)),
            ),
            Precision::Pair,
        ),
        PsSum0 | PsSum1 => fp(FloatOp::Sum(u8::from(ins.op == PsSum1)), Precision::Pair),
        PsMuls0 | PsMuls1 => fp(
            FloatOp::MulScalar(u8::from(ins.op == PsMuls1)),
            Precision::Pair,
        ),
        PsMadds0 | PsMadds1 => fp(
            FloatOp::MaddScalar(u8::from(ins.op == PsMadds1)),
            Precision::Pair,
        ),
        Mffs => fp(FloatOp::ReadStatus, Precision::Double),
        Mtfsf => fp(
            FloatOp::WriteStatus(((word >> 17) & 255) as u8),
            Precision::Double,
        ),
        Mtfsb0 | Mtfsb1 => fp(FloatOp::SetStatusBit(ins.op == Mtfsb1), Precision::Double),
        Mcrfs => fp(FloatOp::MoveStatusField, Precision::Double),
        Mtfsfi => fp(FloatOp::StatusImmediate, Precision::Double),
        _ => Op::Unsupported(format!("{:?}", ins.op)),
    }
}
