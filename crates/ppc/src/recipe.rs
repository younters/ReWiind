//! How the integer, rotate, CR and XER instructions compute their results, written once.
//!
//! A code generator implements [`Emit`]: a few 32- and 64-bit operations and guest register
//! access. [`emit`] then builds each instruction from them. The tests run the same recipes
//! on a [`Cpu`](crate::Cpu) and compare them with the reference evaluator.

use crate::{Alu, Assign, Op, Special, Value, XER_CA, XER_OV, XER_SO, XER_WRITE_MASK};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reg {
    Gpr(u8),
    Cr,
    Lr,
    Ctr,
    Xer,
}

impl Reg {
    pub fn all() -> impl Iterator<Item = Self> {
        (0..32)
            .map(Self::Gpr)
            .chain([Self::Cr, Self::Lr, Self::Ctr, Self::Xer])
    }

    /// Bits 0-31 are the GPRs, then CR, LR, CTR and XER.
    pub const fn bit(self) -> u64 {
        match self {
            Self::Gpr(r) => 1 << r,
            Self::Cr => 1 << 32,
            Self::Lr => 1 << 33,
            Self::Ctr => 1 << 34,
            Self::Xer => 1 << 35,
        }
    }
}

/// An operation with one input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Un {
    ExtendByte,
    ExtendHalf,
    LeadingZeros,
    TrailingZeros,
    /// 32 to 64 bits.
    Zext,
    Sext,
    /// 64 to 32 bits.
    Wrap,
}

/// An operation with two inputs. A comparison gives 0 or 1. The amount of a 32-bit shift is
/// below 32. The amount of a 64-bit shift is a 32-bit value below 64.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bin {
    Add,
    Sub,
    Mul,
    /// The divisor is not zero and the quotient fits.
    Div,
    DivUnsigned,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Sar,
    Rotl,
    Eq,
    Ne,
    Less,
    LessUnsigned,
    Add64,
    Mul64,
    Shl64,
    Shr64,
    Sar64,
}

impl Un {
    /// Whether the result has 64 bits.
    pub fn wide(self) -> bool {
        matches!(self, Self::Zext | Self::Sext)
    }

    pub fn eval(self, a: u64) -> u64 {
        let low = a as u32;
        match self {
            Self::ExtendByte => u64::from(low as i8 as u32),
            Self::ExtendHalf => u64::from(low as i16 as u32),
            Self::LeadingZeros => low.leading_zeros().into(),
            Self::TrailingZeros => low.trailing_zeros().into(),
            Self::Zext | Self::Wrap => low.into(),
            Self::Sext => low as i32 as u64,
        }
    }
}

impl Bin {
    /// Whether the result has 64 bits.
    pub fn wide(self) -> bool {
        matches!(
            self,
            Self::Add64 | Self::Mul64 | Self::Shl64 | Self::Shr64 | Self::Sar64
        )
    }

    pub fn eval(self, a: u64, b: u64) -> u64 {
        let (x, y) = (a as u32, b as u32);
        let (sx, sy) = (x as i32, y as i32);
        let low = match self {
            Self::Add => x.wrapping_add(y),
            Self::Sub => x.wrapping_sub(y),
            Self::Mul => x.wrapping_mul(y),
            Self::Div => (sx / sy) as u32,
            Self::DivUnsigned => x / y,
            Self::And => x & y,
            Self::Or => x | y,
            Self::Xor => x ^ y,
            Self::Shl => x << y,
            Self::Shr => x >> y,
            Self::Sar => (sx >> y) as u32,
            Self::Rotl => x.rotate_left(y),
            Self::Eq => (x == y).into(),
            Self::Ne => (x != y).into(),
            Self::Less => (sx < sy).into(),
            Self::LessUnsigned => (x < y).into(),
            Self::Add64 => return a.wrapping_add(b),
            Self::Mul64 => return a.wrapping_mul(b),
            Self::Shl64 => return a << y,
            Self::Shr64 => return a >> y,
            Self::Sar64 => return (a as i64 >> y) as u64,
        };
        low.into()
    }
}

pub trait Emit {
    type V: Clone;
    fn imm(&mut self, value: u32) -> Self::V;
    fn un(&mut self, op: Un, a: Self::V) -> Self::V;
    fn bin(&mut self, op: Bin, a: Self::V, b: Self::V) -> Self::V;
    /// `yes` when the 32-bit `condition` is not zero. Both values are computed.
    fn select(&mut self, condition: Self::V, yes: Self::V, no: Self::V) -> Self::V;
    fn read(&mut self, reg: Reg) -> Self::V;
    fn write(&mut self, reg: Reg, value: Self::V);
    /// Compute a value now, because it is used more than once or after another register is
    /// written. A plain register read may stay one, so use it before writing that register.
    fn share(&mut self, value: Self::V) -> Self::V {
        value
    }

    fn with(&mut self, op: Bin, a: Self::V, b: u32) -> Self::V {
        let b = self.imm(b);
        self.bin(op, a, b)
    }
}

pub fn operand<E: Emit>(e: &mut E, value: Value) -> E::V {
    match value {
        Value::Reg(reg) => e.read(Reg::Gpr(reg)),
        Value::Imm(imm) => e.imm(imm),
        Value::Carry => {
            let xer = e.read(Reg::Xer);
            let bit = e.with(Bin::Shr, xer, 29);
            e.with(Bin::And, bit, 1)
        }
    }
}

/// `reg = reg & !mask | bits`.
fn insert<E: Emit>(e: &mut E, reg: Reg, mask: u32, bits: E::V) {
    let old = e.read(reg);
    let kept = e.with(Bin::And, old, !mask);
    let new = e.bin(Bin::Or, bits, kept);
    e.write(reg, new);
}

pub fn cr_field<E: Emit>(e: &mut E, field: u8, bits: E::V) {
    let shift = 28 - 4 * u32::from(field);
    let bits = match shift {
        0 => bits,
        _ => e.with(Bin::Shl, bits, shift),
    };
    insert(e, Reg::Cr, 15 << shift, bits);
}

/// CR field from a comparison, with the summary overflow copy.
fn compare<E: Emit>(e: &mut E, field: u8, a: E::V, b: E::V, signed: bool) {
    let less = if signed { Bin::Less } else { Bin::LessUnsigned };
    let less = e.bin(less, a.clone(), b.clone());
    let unequal = e.bin(Bin::Ne, a, b);
    let (lt, gt, eq) = (e.imm(8), e.imm(4), e.imm(2));
    let order = e.select(unequal, gt, eq);
    let order = e.select(less, lt, order);
    let xer = e.read(Reg::Xer);
    let summary = e.with(Bin::Shr, xer, 31);
    let bits = e.bin(Bin::Or, order, summary);
    cr_field(e, field, bits);
}

fn alu<E: Emit>(e: &mut E, op: Alu, a: E::V, b: E::V) -> E::V {
    let plain = match op {
        Alu::Add => Bin::Add,
        Alu::Mul => Bin::Mul,
        Alu::And | Alu::AndNot | Alu::Nand => Bin::And,
        Alu::Or | Alu::OrNot | Alu::Nor => Bin::Or,
        Alu::Xor | Alu::Eqv => Bin::Xor,
        Alu::Sub => return e.bin(Bin::Sub, b, a),
        Alu::ExtendByte => return e.un(Un::ExtendByte, a),
        Alu::ExtendHalf => return e.un(Un::ExtendHalf, a),
        Alu::LeadingZeros => return e.un(Un::LeadingZeros, a),
        Alu::MulHigh | Alu::MulHighUnsigned => {
            let extend = if op == Alu::MulHigh {
                Un::Sext
            } else {
                Un::Zext
            };
            let (a, b) = (e.un(extend, a), e.un(extend, b));
            let product = e.bin(Bin::Mul64, a, b);
            return high(e, product);
        }
        // A 64-bit shift by up to 63 gives the 32-bit result for every guest amount.
        Alu::Shl | Alu::Shr | Alu::Sar => {
            let (extend, shift) = match op {
                Alu::Shl => (Un::Zext, Bin::Shl64),
                Alu::Shr => (Un::Zext, Bin::Shr64),
                _ => (Un::Sext, Bin::Sar64),
            };
            let a = e.un(extend, a);
            let amount = e.with(Bin::And, b, 63);
            let shifted = e.bin(shift, a, amount);
            return e.un(Un::Wrap, shifted);
        }
        Alu::Div | Alu::DivUnsigned => unreachable!("division sets overflow state"),
    };
    match op {
        Alu::AndNot | Alu::OrNot => {
            let b = e.with(Bin::Xor, b, !0);
            e.bin(plain, a, b)
        }
        Alu::Eqv | Alu::Nand | Alu::Nor => {
            let inner = e.bin(plain, a, b);
            e.with(Bin::Xor, inner, !0)
        }
        _ => e.bin(plain, a, b),
    }
}

fn high<E: Emit>(e: &mut E, wide: E::V) -> E::V {
    let high = e.with(Bin::Shr64, wide, 32);
    e.un(Un::Wrap, high)
}

fn assign<E: Emit>(e: &mut E, op: Assign) {
    let (a, b) = (operand(e, op.a), operand(e, op.b));
    let mut carry = None;
    let mut overflow = None;
    let result = match op.op {
        Alu::Add | Alu::Sub if op.carry_in || op.carry_out || op.overflow => {
            let sub = op.op == Alu::Sub;
            let a = if sub { e.with(Bin::Xor, a, !0) } else { a };
            let (a, b) = (e.share(a), e.share(b));
            let cin = match (op.carry_in, sub) {
                (true, _) => Some(operand(e, Value::Carry)),
                (false, true) => Some(e.imm(1)),
                (false, false) => None,
            };
            let result = if op.carry_out && cin.is_some() {
                let (l, r) = (e.un(Un::Zext, a.clone()), e.un(Un::Zext, b.clone()));
                let sum = e.bin(Bin::Add64, l, r);
                let cin = cin.map(|cin| e.un(Un::Zext, cin)).expect("checked above");
                let sum = e.bin(Bin::Add64, sum, cin);
                let sum = e.share(sum);
                carry = Some(high(e, sum.clone()));
                e.un(Un::Wrap, sum)
            } else {
                let sum = e.bin(Bin::Add, a.clone(), b.clone());
                match cin {
                    Some(cin) => e.bin(Bin::Add, sum, cin),
                    None => sum,
                }
            };
            let result = e.share(result);
            if op.carry_out && carry.is_none() {
                carry = Some(e.bin(Bin::LessUnsigned, result.clone(), a.clone()));
            }
            if op.overflow {
                // Both inputs have the sign that the result lacks.
                let (l, r) = (
                    e.bin(Bin::Xor, a, result.clone()),
                    e.bin(Bin::Xor, b, result.clone()),
                );
                let signs = e.bin(Bin::And, l, r);
                overflow = Some(e.with(Bin::Shr, signs, 31));
            }
            result
        }
        Alu::Mul if op.overflow => {
            let (a, b) = (e.un(Un::Sext, a), e.un(Un::Sext, b));
            let product = e.bin(Bin::Mul64, a, b);
            let product = e.share(product);
            let result = e.un(Un::Wrap, product.clone());
            let result = e.share(result);
            let (top, sign) = (high(e, product), e.with(Bin::Sar, result.clone(), 31));
            overflow = Some(e.bin(Bin::Ne, top, sign));
            result
        }
        // Spec 01 section 3: division by zero and the one overflowing quotient.
        Alu::Div | Alu::DivUnsigned => {
            let signed = op.op == Alu::Div;
            let (a, b) = (e.share(a), e.share(b));
            let mut bad = e.with(Bin::Eq, b.clone(), 0);
            if signed {
                let minimum = e.with(Bin::Eq, a.clone(), 1 << 31);
                let minus = e.with(Bin::Eq, b.clone(), !0);
                let wraps = e.bin(Bin::And, minimum, minus);
                bad = e.bin(Bin::Or, bad, wraps);
            }
            let bad = e.share(bad);
            let one = e.imm(1);
            let divisor = e.select(bad.clone(), one, b);
            let (divide, undefined) = if signed {
                (Bin::Div, e.with(Bin::Sar, a.clone(), 31))
            } else {
                (Bin::DivUnsigned, e.imm(0))
            };
            let quotient = e.bin(divide, a, divisor);
            overflow = Some(bad.clone());
            e.select(bad, undefined, quotient)
        }
        Alu::Sar if op.carry_out || matches!(op.b, Value::Imm(0..32)) => {
            let (a, b) = (e.share(a), e.share(b));
            if op.carry_out {
                // A negative value loses one bits.
                let amount = e.with(Bin::And, b.clone(), 63);
                let zeros = e.un(Un::TrailingZeros, a.clone());
                let lost = e.bin(Bin::LessUnsigned, zeros, amount);
                let negative = e.with(Bin::Shr, a.clone(), 31);
                let lost = e.bin(Bin::And, negative, lost);
                carry = Some(e.share(lost));
            }
            match op.b {
                Value::Imm(0..32) => e.bin(Bin::Sar, a, b),
                _ => alu(e, Alu::Sar, a, b),
            }
        }
        op => alu(e, op, a, b),
    };
    let flags = op.carry_out || op.overflow || op.record;
    let result = if flags { e.share(result) } else { result };
    if op.carry_out {
        let carry = carry.unwrap_or_else(|| e.imm(0));
        let bit = e.with(Bin::Shl, carry, XER_CA.trailing_zeros());
        insert(e, Reg::Xer, XER_CA, bit);
    }
    if op.overflow {
        let overflow = overflow.unwrap_or_else(|| e.imm(0));
        let (set, clear) = (e.imm(XER_OV | XER_SO), e.imm(0));
        let bits = e.select(overflow, set, clear);
        insert(e, Reg::Xer, XER_OV, bits);
    }
    finish(e, op.dst, result, op.record);
}

fn finish<E: Emit>(e: &mut E, dst: u8, result: E::V, record: bool) {
    // The result may still be a read of `dst`, so that write comes last.
    if record {
        let zero = e.imm(0);
        compare(e, 0, result.clone(), zero, true);
    }
    e.write(Reg::Gpr(dst), result);
}

/// Emit an instruction that cannot fault or leave its block.
pub fn emit<E: Emit>(e: &mut E, op: &Op) {
    match *op {
        Op::Noop { supervisor: false } | Op::Cache { .. } => {}
        Op::Assign(op) => assign(e, op),
        Op::Compare {
            field,
            a,
            b,
            signed,
        } => {
            let (a, b) = (operand(e, a), operand(e, b));
            let (a, b) = (e.share(a), e.share(b));
            compare(e, field, a, b, signed);
        }
        Op::Rotate {
            dst,
            src,
            shift,
            mask,
            insert,
            record,
        } => {
            let mut result = e.read(Reg::Gpr(src));
            if shift != Value::Imm(0) {
                let shift = operand(e, shift);
                result = e.bin(Bin::Rotl, result, shift);
            }
            if mask != !0 {
                result = e.with(Bin::And, result, mask);
            }
            if insert {
                let old = e.read(Reg::Gpr(dst));
                let kept = e.with(Bin::And, old, !mask);
                result = e.bin(Bin::Or, result, kept);
            }
            let result = if record { e.share(result) } else { result };
            finish(e, dst, result, record);
        }
        Op::CrBit { dst, a, b, table } => {
            let cr = e.read(Reg::Cr);
            let cr = e.share(cr);
            let bit = |e: &mut E, index: u8| {
                let bit = e.with(Bin::Shr, cr.clone(), u32::from(31 - index));
                e.with(Bin::And, bit, 1)
            };
            let (high, low) = (bit(e, a), bit(e, b));
            let high = e.with(Bin::Shl, high, 1);
            let index = e.bin(Bin::Or, high, low);
            let table = e.imm(table.into());
            let bit = e.bin(Bin::Shr, table, index);
            let bit = e.with(Bin::And, bit, 1);
            let shift = u32::from(31 - dst);
            let bit = e.with(Bin::Shl, bit, shift);
            insert(e, Reg::Cr, 1 << shift, bit);
        }
        Op::CrField { dst, src } => {
            let cr = e.read(Reg::Cr);
            let bits = e.with(Bin::Shr, cr, u32::from(28 - 4 * src));
            let bits = e.with(Bin::And, bits, 15);
            cr_field(e, dst, bits);
        }
        Op::Special {
            reg,
            special,
            write,
        } => special_move(e, Reg::Gpr(reg), special, write),
        _ => unreachable!("only infallible instructions have a recipe"),
    }
}

fn special_move<E: Emit>(e: &mut E, gpr: Reg, special: Special, write: bool) {
    let special = match special {
        Special::Spr(1) => Reg::Xer,
        Special::Spr(8) => Reg::Lr,
        Special::Spr(9) => Reg::Ctr,
        Special::Cr => Reg::Cr,
        Special::CrMask(fields) => {
            let mask = (0..8)
                .filter(|field| fields & (0x80 >> field) != 0)
                .fold(0, |bits, field| bits | (0xf000_0000 >> (4 * field)));
            let new = e.read(gpr);
            let new = e.with(Bin::And, new, mask);
            return insert(e, Reg::Cr, mask, new);
        }
        Special::XerToCr(field) => {
            let xer = e.read(Reg::Xer);
            let bits = e.with(Bin::Shr, xer, 28);
            cr_field(e, field, bits);
            let xer = e.read(Reg::Xer);
            let cleared = e.with(Bin::And, xer, !(XER_SO | XER_OV | XER_CA));
            return e.write(Reg::Xer, cleared);
        }
        _ => unreachable!("only infallible instructions have a recipe"),
    };
    let (from, to) = if write {
        (gpr, special)
    } else {
        (special, gpr)
    };
    let mut value = e.read(from);
    if to == Reg::Xer {
        value = e.with(Bin::And, value, XER_WRITE_MASK);
    }
    e.write(to, value);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Access, Cpu, Result, State, Store};

    struct Registers(Cpu);

    impl Emit for Registers {
        type V = u64;
        fn imm(&mut self, value: u32) -> u64 {
            value.into()
        }
        fn un(&mut self, op: Un, a: u64) -> u64 {
            op.eval(a)
        }
        fn bin(&mut self, op: Bin, a: u64, b: u64) -> u64 {
            op.eval(a, b)
        }
        fn select(&mut self, condition: u64, yes: u64, no: u64) -> u64 {
            if condition != 0 { yes } else { no }
        }
        fn read(&mut self, reg: Reg) -> u64 {
            (*self.reg(reg)).into()
        }
        fn write(&mut self, reg: Reg, value: u64) {
            *self.reg(reg) = u32::try_from(value).unwrap();
        }
    }

    impl Registers {
        fn reg(&mut self, reg: Reg) -> &mut u32 {
            match reg {
                Reg::Gpr(r) => &mut self.0.gpr[usize::from(r)],
                Reg::Cr => &mut self.0.cr,
                Reg::Lr => &mut self.0.lr,
                Reg::Ctr => &mut self.0.ctr,
                Reg::Xer => &mut self.0.xer,
            }
        }
    }

    impl State for Registers {
        fn cpu(&mut self) -> &mut Cpu {
            &mut self.0
        }
        fn load(&mut self, _: Access) -> Result<u64> {
            unreachable!()
        }
        fn store(&mut self, _: Store) -> Result<()> {
            unreachable!()
        }
        fn check(&mut self, _: Access, _: bool) -> Result<()> {
            unreachable!()
        }
        fn check_cache_store_translation(&self, _: u32) -> Result<()> {
            unreachable!()
        }
        fn check_cache_zero(&self, _: u32) -> Result<()> {
            unreachable!()
        }
        fn reserve(&mut self, _: u32) -> Result<()> {
            unreachable!()
        }
        fn conditional_store(&mut self, _: Store) -> Result<bool> {
            unreachable!()
        }
        fn read_spr(&mut self, spr: u16) -> Result<u32> {
            Ok(*self.reg(Self::spr(spr)))
        }
        fn write_spr(&mut self, spr: u16, value: u32) -> Result<()> {
            let mask = if spr == 1 { XER_WRITE_MASK } else { !0 };
            *self.reg(Self::spr(spr)) = value & mask;
            Ok(())
        }
        fn invalidate(&mut self, _: u32) -> Result<()> {
            unreachable!()
        }
    }

    impl Registers {
        fn spr(spr: u16) -> Reg {
            match spr {
                1 => Reg::Xer,
                8 => Reg::Lr,
                _ => Reg::Ctr,
            }
        }
    }

    #[test]
    fn recipes_match_the_evaluator() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 16) as u32
        };
        let mut seen = std::collections::BTreeMap::new();
        for round in 0..5_000_000 {
            // Most of these instructions are under primary opcodes 31 and 19. The moves need
            // their exact words: mfcr, mcrxr, mfxer, mflr, mfctr, mtxer, mtlr, mtctr, mcrf.
            const MOVES: [u32; 9] = [
                0x7c00_0026,
                0x7c00_0400,
                0x7c01_02a6,
                0x7c08_02a6,
                0x7c09_02a6,
                0x7c01_03a6,
                0x7c08_03a6,
                0x7c09_03a6,
                0x4c00_0000,
            ];
            let word = match round % 5 {
                0 => next(),
                1 => (next() & 0x03ff_ffff) | (19 << 26),
                2 => match MOVES[next() as usize % MOVES.len()] {
                    mcrxr @ 0x7c00_0400 => mcrxr | (next() & 0x0380_0000),
                    mcrf @ 0x4c00_0000 => mcrf | (next() & 0x039c_0000),
                    word => word | (next() & 0x03e0_0000),
                },
                _ => (next() & 0x03ff_ffff) | (31 << 26),
            };
            let op = crate::lower(word);
            let special = |special| {
                use Special::*;
                matches!(special, Spr(1 | 8 | 9) | Cr | CrMask(_) | XerToCr(_))
            };
            match op {
                Op::Assign(_)
                | Op::Compare { .. }
                | Op::Rotate { .. }
                | Op::CrBit { .. }
                | Op::CrField { .. } => {}
                Op::Special { special: s, .. } if special(s) => {}
                _ => continue,
            }
            let mut cpu = Cpu::default();
            for reg in &mut cpu.gpr {
                *reg = match next() % 8 {
                    0 => 0,
                    1 => u32::MAX,
                    2 => 1 << 31,
                    3 => next() % 70,
                    _ => next(),
                };
            }
            (cpu.cr, cpu.lr, cpu.ctr) = (next(), next(), next());
            cpu.xer = next() & XER_WRITE_MASK;
            let mut expected = Registers(cpu.clone());
            crate::evaluate(&mut expected, &op).unwrap();
            let mut actual = Registers(cpu);
            emit(&mut actual, &op);
            actual.0.pc = expected.0.pc;
            assert!(actual.0 == expected.0, "{op:?}");
            *seen.entry(crate::mnemonic(word)).or_insert(0) += 1;
        }
        assert!(
            seen.contains_key("mcrf") && seen.len() > 100 && seen.values().all(|&n| n > 5),
            "{seen:?}"
        );
    }
}
