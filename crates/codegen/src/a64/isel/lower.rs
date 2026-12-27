//! Instructions for each operation.

use super::*;

/// `D` (64-bit) or `Q` forms of a vector instruction, and its lane size.
fn arrangement(ty: Ty) -> u32 {
    if ty.bits() == 128 { Q | 1 << 22 } else { 0 }
}
/// The same for instructions that pick an integer lane size at bits 22 and 23.
fn int_arrangement(ty: Ty) -> u32 {
    if ty.bits() == 128 {
        Q | 3 << 22
    } else {
        2 << 22
    }
}

impl Select<'_> {
    /// Chooses the instructions for `v` if something reads it.
    pub(super) fn value(&mut self, v: V) {
        let i = self.i(v);
        match i.op {
            Op::Store => return self.store(&i),
            Op::Call => return self.call(i.imm as u32, v, i.ty),
            Op::Load => return self.load(v, &i),
            _ => {}
        }
        // Read by nothing chosen, or its readers read another value's register.
        let Some(d) = self.regs[v as usize] else {
            return;
        };
        if i.ty.is_vector() {
            self.vector(v, &i, d);
        } else if matches!(i.ty, Ty::F32 | Ty::F64) {
            self.scalar_float(v, &i, d);
        } else {
            self.integer(v, &i, d);
        }
    }

    fn load(&mut self, v: V, i: &Inst) {
        if let Some(&how) = self.absorbed.get(&v) {
            match how {
                Absorbed::Signed(d, wide) => {
                    let (word, log) = load_word(i.ty);
                    let opc = if wide { 2 << 22 } else { 3 << 22 };
                    let word = (word & !(3 << 22)) | opc;
                    self.access(i, word, log, O::Def(d), true);
                }
                Absorbed::Float(d) => {
                    let ty = if i.ty.bits() == 32 { Ty::F32 } else { Ty::F64 };
                    let (word, log) = load_word(ty);
                    self.access(i, word, log, O::Def(d), true);
                }
            }
            return;
        }
        let Some(d) = self.regs[v as usize] else {
            return;
        };
        let (word, log) = load_word(i.ty);
        self.access(i, word, log, O::Def(d), true);
    }

    /// `v`, through conversions that change nothing, if it is a load with one reader that no
    /// register was asked for.
    fn lone_load(&self, v: V) -> Option<V> {
        (self.i(v).op == Op::Load
            && self.once(v)
            && self.regs[v as usize].is_none()
            && !self.absorbed.contains_key(&v))
        .then_some(v)
    }

    fn store(&mut self, i: &Inst) {
        let value = i.args[1];
        let ty = i.ty;
        let mut root = value;
        // An integer that only comes from a float register, perhaps with its bytes reversed.
        if matches!(ty, Ty::I32 | Ty::I64) && self.once(value) {
            let j = self.i(value);
            let float = |s: &Self, v: V| {
                let i = s.i(v);
                i.op == Op::Bitcast && !s.f.ty(i.args[0]).is_int() && s.regs[v as usize].is_none()
            };
            let to = if ty == Ty::I32 { Ty::F32 } else { Ty::F64 };
            let (word, log) = store_word(to);
            if float(self, value) {
                let r = self.reg(j.args[0]);
                return self.access(i, word, log, O::Use(r), false);
            }
            if j.op == Op::Bswap && self.once(j.args[0]) && float(self, j.args[0]) {
                let r = self.reg(self.i(j.args[0]).args[0]);
                let d = self.float();
                self.reverse_float(d, r, ty);
                return self.access(i, word, log, O::Use(d), false);
            }
        }
        if ty.bits() == 64 && !ty.is_int() && self.f.as_const(value) == Some(0) {
            let (word, log) = store_word(Ty::I64);
            return self.access(i, word, log, O::Zero, false);
        }
        if ty == Ty::F32 && self.f.as_const(value) == Some(0) {
            let (word, log) = store_word(Ty::I32);
            return self.access(i, word, log, O::Zero, false);
        }
        // A store reads no more than its size.
        while let j = self.i(root)
            && matches!(j.op, Op::Zext | Op::Sext)
            && !j.ty.is_vector()
            && self.f.ty(j.args[0]).bits() >= ty.bits()
        {
            root = j.args[0];
        }
        let (word, log) = store_word(ty);
        let r = self.z(root);
        self.access(i, word, log, r, false);
    }

    fn reverse_float(&mut self, d: VReg, n: VReg, ty: Ty) {
        // rev32.8b or rev64.8b
        self.rr(
            if ty.bits() == 32 {
                0x2e20_0800
            } else {
                0x0e20_0800
            },
            d,
            n,
        );
    }

    fn integer(&mut self, v: V, i: &Inst, d: VReg) {
        let [a, b, c] = i.args;
        let ty = i.ty;
        let wide = if ty == Ty::I64 { W } else { 0 };
        let constant = if i.arg_count() > 1 {
            self.f.as_const(b)
        } else {
            None
        };
        match i.op {
            Op::Add | Op::Sub => self.add(i, d, wide),
            Op::Mul => {
                let (n, m) = (self.i(a), self.i(b));
                if ty == Ty::I64
                    && n.op == m.op
                    && matches!(n.op, Op::Zext | Op::Sext)
                    && self.f.ty(n.args[0]) == Ty::I32
                    && self.f.ty(m.args[0]) == Ty::I32
                {
                    let word = if n.op == Op::Zext {
                        0x9ba0_7c00
                    } else {
                        0x9b20_7c00
                    };
                    let (n, m) = (self.reg(n.args[0]), self.reg(m.args[0]));
                    return self.rrr(word, d, n, m);
                }
                let (n, m) = (self.reg(a), self.reg(b));
                self.rrr(0x1b00_7c00 | wide, d, n, m);
            }
            Op::Udiv => {
                let (n, m) = (self.zreg(a), self.zreg(b));
                self.rrr(0x1ac0_0800 | wide, d, n, m);
            }
            Op::Sdiv => {
                let (n, m) = (self.sreg(a), self.sreg(b));
                self.rrr(0x1ac0_0c00 | wide, d, n, m);
            }
            Op::And | Op::Or | Op::Xor => self.logic(i, d, wide),
            Op::Shl | Op::Lshr | Op::Ashr | Op::Rotl => self.shift(i, d, wide, constant),
            Op::Fshr => {
                if let Some(n) = self.f.as_const(c) {
                    let (h, l) = (self.z(a), self.z(b));
                    let word = 0x93c0_0000 | ((n & 63) as u32) << 10;
                    self.word(word, &[(O::Def(d), RD), (h, RN), (l, RM)]);
                } else {
                    // (a << 1 << (63 - c)) | b >> c
                    let (h, l, n) = (self.reg(a), self.reg(b), self.reg(c));
                    let (not, high, up, low) = (self.int(), self.int(), self.int(), self.int());
                    self.word(0x2a20_03e0, &[(O::Def(not), RD), (O::Use(n), RM)]);
                    self.rr(0xd37f_f800, high, h);
                    self.rrr(0x9ac0_2000, up, high, not);
                    self.rrr(0x9ac0_2400, low, l, n);
                    self.rrr(0xaa00_0000, d, up, low);
                }
            }
            Op::Umin | Op::Umax | Op::Smin | Op::Smax => {
                let cc = match i.op {
                    Op::Umin => Cc::Ult,
                    Op::Umax => Cc::Ugt,
                    Op::Smin => Cc::Slt,
                    _ => Cc::Sgt,
                };
                let cond = self.compare(cc, a, b, None);
                let (n, m) = (self.z(a), self.z(b));
                self.word(
                    0x1a80_0000 | wide | (cond as u32) << 12,
                    &[(O::Def(d), RD), (n, RN), (m, RM)],
                );
            }
            Op::Clz | Op::Ctz if ty.bits() >= 32 => {
                let mut n = self.reg(a);
                if i.op == Op::Ctz {
                    let t = self.int();
                    self.rr(0x5ac0_0000 | wide, t, n);
                    n = t;
                }
                self.rr(0x5ac0_1000 | wide, d, n);
            }
            Op::Bswap => {
                let n = self.reg(a);
                let word = match ty {
                    Ty::I16 => 0x5ac0_0400,
                    Ty::I32 => 0x5ac0_0800,
                    _ => 0xdac0_0c00,
                };
                self.rr(word, d, n);
            }
            Op::Zext => {
                // `root` has taken the clean ones.
                let j = self.i(a);
                if j.op == Op::Bswap && j.ty == Ty::I16 {
                    let n = self.reg(j.args[0]);
                    let t = self.int();
                    self.rr(0x5ac0_0800, t, n);
                    return self.rr(0x5310_7c00, d, t);
                }
                let n = self.reg(a);
                match self.f.ty(a).bits() {
                    1 => self.rr(0x1200_0000, d, n),
                    8 => self.rr(0x1200_1c00, d, n),
                    16 => self.rr(0x1200_3c00, d, n),
                    _ => self.word(0x2a00_03e0, &[(O::Def(d), RD), (O::Use(n), RM)]),
                }
            }
            Op::Sext => {
                let from = self.f.ty(a).bits();
                if let Some(load) = self.lone_load(self.root(a))
                    && self.f.ty(load).bits() == from
                    && (from == 8 || from == 16 || (from == 32 && ty == Ty::I64))
                {
                    self.absorbed
                        .insert(load, Absorbed::Signed(d, ty == Ty::I64));
                    return;
                }
                let j = self.i(a);
                if j.op == Op::Bswap && j.ty == Ty::I16 && ty == Ty::I32 {
                    let n = self.reg(j.args[0]);
                    let t = self.int();
                    self.rr(0x5ac0_0800, t, n);
                    return self.rr(0x1310_7c00, d, t);
                }
                if from == 1 && self.flagged(self.root(a)) {
                    let cond = self.flags(a);
                    let word = 0x5a9f_03e0 | wide | (cond.not() as u32) << 12;
                    return self.word(word, &[(O::Def(d), RD)]);
                }
                let n = self.reg(a);
                let word = if wide != 0 { 0x9340_0000 } else { 0x1300_0000 };
                self.rr(word | (from - 1) << 10, d, n);
            }
            Op::Trunc => {
                // To one bit.
                let (n, bit) = self.bit_of(a, 0);
                let ty = if bit > 31 { Ty::I64 } else { Ty::I32 };
                self.ubfm(d, n, bit.into(), bit.into(), ty);
            }
            Op::Bitcast => {
                let n = self.reg(a);
                self.rr(
                    if ty == Ty::I64 {
                        0x9e66_0000
                    } else {
                        0x1e26_0000
                    },
                    d,
                    n,
                );
            }
            Op::Icmp(_) | Op::Fcmp(_) | Op::AllOf | Op::AnyOf => self.condition(v, i, d),
            Op::Select => {
                let cond = self.flags(a);
                let (n, m) = (self.z(b), self.z(c));
                let one = |s: &Self, v: V| s.f.as_const(v) == Some(1);
                let ones = |s: &Self, v: V| s.f.as_const(v) == Some(ty.mask()) && ty.bits() >= 32;
                let base = 0x1a80_0000 | wide;
                let (word, n, m) = if one(self, c) {
                    (base | 0x400 | (cond as u32) << 12, n, O::Zero)
                } else if one(self, b) {
                    (base | 0x400 | (cond.not() as u32) << 12, m, O::Zero)
                } else if ones(self, c) {
                    (base | 1 << 30 | (cond as u32) << 12, n, O::Zero)
                } else if ones(self, b) {
                    (base | 1 << 30 | (cond.not() as u32) << 12, m, O::Zero)
                } else {
                    (base | (cond as u32) << 12, n, m)
                };
                self.word(word, &[(O::Def(d), RD), (n, RN), (m, RM)]);
            }
            Op::Lane => {
                let n = self.reg(a);
                let word = match (ty, i.imm) {
                    (Ty::I32, 0) => 0x1e26_0000,
                    (Ty::I64, 0) => 0x9e66_0000,
                    (Ty::I32, _) => 0x0e0c_3c00,
                    _ => 0x4e18_3c00,
                };
                self.rr(word, d, n);
            }
            Op::FptosiSat => {
                let n = self.reg(a);
                let double = if self.f.ty(a) == Ty::F64 { 1 << 22 } else { 0 };
                self.rr(0x1e38_0000 | wide | double, d, n);
            }
            Op::SymAddr => self.push(Kind::Address(i.imm as Sym), 0, &[(O::Def(d), RD)]),
            Op::SlotAddr => {
                let offset = self.slots[i.imm as usize];
                self.push(Kind::Slot(offset), 0, &[(O::Def(d), RD)]);
            }
            Op::Param => {}
            _ => self.fail("operation", v),
        }
    }

    /// An `I1` in a register.
    fn condition(&mut self, v: V, i: &Inst, d: VReg) {
        if let Op::Fcmp(cc) = i.op
            && float_cond(cc).is_none()
        {
            // Two conditions: less or greater, equal or unordered, or none or all.
            if cc.0 == 0 || cc.0 == 15 {
                let mut inst = plain(Kind::Int(u64::from(cc.0 == 15)), 0);
                inst.at[0] = RD;
                return self.now.push((inst, vec![Operand::reg_def(d)]));
            }
            let one = if cc.0 & Fcc::EQ != 0 {
                Fcc::EQ
            } else {
                Fcc::LT
            };
            let first = self.float_compare(Fcc(one), i.args[0], i.args[1], None);
            let t = self.int();
            let second = float_cond(Fcc(cc.0 & !one));
            let (Some(first), Some(second)) = (first, second) else {
                return self.fail("condition", v);
            };
            self.cset(t, first);
            // t if the second does not hold, else one.
            return self.word(
                0x1a80_0400 | (second.not() as u32) << 12,
                &[(O::Def(d), RD), (O::Use(t), RN), (O::Zero, RM)],
            );
        }
        // One bit: no flags.
        if let Op::Icmp(cc) = i.op {
            let a = i.args[0];
            let zero = self.f.as_const(i.args[1]) == Some(0);
            let ty = self.f.ty(a);
            let j = self.i(a);
            if zero
                && cc == Cc::Ne
                && j.op == Op::And
                && let Some(mask) = self.f.as_const(j.args[1])
                && mask.is_power_of_two()
            {
                let (n, bit) = self.bit_of(j.args[0], mask.trailing_zeros() as u8);
                return self.ubfm(d, n, bit.into(), bit.into(), ty);
            }
            if zero && cc == Cc::Slt {
                let n = self.reg(a);
                let top = ty.bits() - 1;
                return self.ubfm(d, n, top, top, ty);
            }
            if zero && cc == Cc::Eq && ty.bits() <= 32 {
                // clz is 32 for zero only.
                let n = self.zreg(a);
                let t = self.int();
                self.rr(0x5ac0_1000, t, n);
                return self.rr(0x5305_7c00, d, t);
            }
        }
        let cond = self.flags(v);
        self.cset(d, cond);
    }

    fn add(&mut self, i: &Inst, d: VReg, wide: u32) {
        let [mut a, mut b, _] = i.args;
        let ty = i.ty;
        let sub = i.op == Op::Sub;
        let op = if sub { 1 << 30 } else { 0 };
        if let Some(n) = self.f.as_const(b) {
            let shift = 64 - ty.bits();
            let mut n = ((n << shift) as i64) >> shift;
            if sub {
                n = n.wrapping_neg();
            }
            let size = n.unsigned_abs();
            if ty == Ty::I32 && size == 1 << 31 {
                // Adding the top bit flips it.
                let r = self.reg(a);
                return self.rr(0x5200_0000 | logical(1 << 31, false).unwrap_or(0), d, r);
            }
            let word = if n < 0 { 0x5100_0000 } else { 0x1100_0000 } | wide;
            let r = self.reg(a);
            if size < 4096 {
                return self.rr(word | (size as u32) << 10, d, r);
            }
            if size & 4095 == 0 && size < 1 << 24 {
                return self.rr(word | 1 << 22 | (size as u32 >> 12) << 10, d, r);
            }
            if size < 1 << 24 {
                let t = self.int();
                self.rr(word | 1 << 22 | (size as u32 >> 12) << 10, t, r);
                return self.rr(word | (size as u32 & 4095) << 10, d, t);
            }
        }
        // Something to fold belongs on the right.
        let folds = |s: &Self, v: V| {
            let i = s.i(v);
            s.once(v)
                && match i.op {
                    Op::Shl | Op::Lshr | Op::Ashr => {
                        s.f.as_const(i.args[1]).is_some() && i.ty.bits() >= 32
                    }
                    Op::Mul => i.ty.bits() >= 32,
                    Op::Zext | Op::Sext => s.f.ty(i.args[0]) == Ty::I32,
                    _ => false,
                }
        };
        if !sub && folds(self, a) && !folds(self, b) {
            std::mem::swap(&mut a, &mut b);
        }
        let j = self.i(b);
        // One more when a condition holds.
        if !sub {
            for (bit, other) in [(b, a), (a, b)] {
                let j = self.i(bit);
                let from = if j.op == Op::Zext {
                    self.root(j.args[0])
                } else {
                    NONE
                };
                if j.op == Op::Zext
                    && self.once(bit)
                    && self.regs[self.root(bit) as usize].is_none()
                    && self.f.ty(from) == Ty::I1
                    && self.flagged(from)
                {
                    let cond = self.flags(from).not();
                    let r = self.reg(other);
                    return self.word(
                        0x1a80_0400 | wide | (cond as u32) << 12,
                        &[(O::Def(d), RD), (O::Use(r), RN), (O::Use(r), RM)],
                    );
                }
            }
        }
        if folds(self, b) && self.regs[b as usize].is_none() {
            if j.op == Op::Mul {
                let (n, m, r) = (self.reg(j.args[0]), self.reg(j.args[1]), self.reg(a));
                let word = 0x1b00_0000 | wide | if sub { 1 << 15 } else { 0 };
                return self.word(
                    word,
                    &[
                        (O::Def(d), RD),
                        (O::Use(n), RN),
                        (O::Use(m), RM),
                        (O::Use(r), RA),
                    ],
                );
            }
            if matches!(j.op, Op::Zext | Op::Sext) {
                let option = if j.op == Op::Zext { 2 } else { 6 };
                let (n, m) = (self.reg(a), self.reg(j.args[0]));
                return self.rrr(0x0b20_0000 | wide | op | option << 13, d, n, m);
            }
        }
        // An index of 32 bits, extended and scaled at once.
        if folds(self, b)
            && self.regs[b as usize].is_none()
            && j.op == Op::Shl
            && ty == Ty::I64
            && let Some(n @ 1..=4) = self.f.as_const(j.args[1])
        {
            let k = self.i(j.args[0]);
            if matches!(k.op, Op::Zext | Op::Sext)
                && self.once(j.args[0])
                && self.f.ty(k.args[0]) == Ty::I32
                && !(k.op == Op::Zext && self.clean(k.args[0]))
            {
                let option = if k.op == Op::Zext { 2 } else { 6 };
                let (r, m) = (self.reg(a), self.reg(k.args[0]));
                let word = 0x0b20_0000 | wide | op | option << 13 | (n as u32) << 10;
                return self.rrr(word, d, r, m);
            }
        }
        let n = self.z(a);
        let (bits, m) = self.shifted(b, ty, true);
        self.word(
            0x0b00_0000 | wide | op | bits,
            &[(O::Def(d), RD), (n, RN), (m, RM)],
        );
    }

    fn shift(&mut self, i: &Inst, d: VReg, wide: u32, constant: Option<u64>) {
        let [a, b, _] = i.args;
        let ty = i.ty;
        let bits = ty.bits();
        let Some(n) = constant else {
            let value = match i.op {
                Op::Lshr => self.zreg(a),
                Op::Ashr => self.sreg(a),
                _ => self.reg(a),
            };
            // The hardware masks the amount as the width does.
            let mut amount = b;
            let j = self.i(b);
            if j.op == Op::And
                && self
                    .f
                    .as_const(j.args[1])
                    .is_some_and(|m| m & u64::from(bits - 1) == u64::from(bits - 1))
                && bits >= 32
                && i.op == Op::Rotl
            {
                amount = j.args[0];
            }
            let m = self.reg(amount);
            let word = match i.op {
                Op::Shl => 0x1ac0_2000,
                Op::Lshr => 0x1ac0_2400,
                Op::Ashr => 0x1ac0_2800,
                _ => {
                    let t = self.int();
                    self.word(0x4b00_03e0, &[(O::Def(t), RD), (O::Use(m), RM)]);
                    return self.rrr(0x1ac0_2c00 | wide, d, value, t);
                }
            };
            return self.rrr(word | wide, d, value, m);
        };
        let n = (n as u32) % bits.max(1);
        match i.op {
            Op::Shl => {
                let j = self.i(a);
                // Shifted-in bits of a masked value: one field insert into zero.
                if j.op == Op::And
                    && self.once(a)
                    && bits >= 32
                    && let Some(mask) = self.f.as_const(j.args[1])
                    && let Some((0, count)) = run(mask & (ty.mask() >> n))
                {
                    let r = self.reg(j.args[0]);
                    return self.ubfm(d, r, (bits - n) % bits, count - 1, ty);
                }
                if ty == Ty::I64
                    && j.op == Op::Zext
                    && self.once(a)
                    && self.f.ty(j.args[0]) == Ty::I32
                    && !self.clean(j.args[0])
                    && n > 0
                {
                    let r = self.reg(j.args[0]);
                    return self.ubfm(d, r, 64 - n, 31.min(63 - n), ty);
                }
                let r = self.reg(a);
                let bits = bits.max(32);
                self.ubfm(d, r, (bits - n) % bits, bits - 1 - n, ty);
            }
            Op::Lshr => {
                let r = self.reg(a);
                self.ubfm(d, r, n, bits - 1, ty);
            }
            Op::Ashr => {
                let word = if wide != 0 { 0x9340_0000 } else { 0x1300_0000 };
                // A signed field: its top bit was shifted up to the sign.
                let j = self.i(a);
                if j.op == Op::Shl
                    && self.once(a)
                    && self.regs[a as usize].is_none()
                    && bits >= 32
                    && let Some(up) = self.f.as_const(j.args[1])
                    && up as u32 <= n
                {
                    let (mut from, mut low, up) = (j.args[0], n - up as u32, up as u32);
                    let mut top = bits - 1 - up;
                    let k = self.i(from);
                    if k.op == Op::Lshr
                        && self.once(from)
                        && self.regs[from as usize].is_none()
                        && let Some(down) = self.f.as_const(k.args[1])
                        && down as u32 <= up
                    {
                        from = k.args[0];
                        low += down as u32;
                        top += down as u32;
                    }
                    let r = self.reg(from);
                    return self.rr(word | low << 16 | top << 10, d, r);
                }
                let r = self.reg(a);
                self.rr(word | n << 16 | (bits - 1) << 10, d, r);
            }
            _ if bits >= 32 => {
                let r = self.reg(a);
                let n = (bits - n) % bits;
                let word = 0x1380_0000 | wide | if wide != 0 { 1 << 22 } else { 0 };
                self.word(
                    word | n << 10,
                    &[(O::Def(d), RD), (O::Use(r), RN), (O::Use(r), RM)],
                );
            }
            _ => self.fail("rotate", a),
        }
    }

    fn logic(&mut self, i: &Inst, d: VReg, wide: u32) {
        let [mut a, mut b, _] = i.args;
        let ty = i.ty;
        let bits = ty.bits();
        if ty == Ty::I1 {
            let not = i.op == Op::Xor && self.f.as_const(b) == Some(1);
            if not && self.flagged(a) {
                let cond = self.flags(a).not();
                return self.cset(d, cond);
            }
            // Combined tests are cheaper in flags than as two registers.
            let compares = |s: &Self, v: V| s.second(v) || (s.flagged(v) && s.once(v));
            if matches!(i.op, Op::And | Op::Or)
                && (compares(self, a) && compares(self, b))
                && (self.halves(a, b) || self.halves(b, a))
            {
                let cond = self.combined(i);
                return self.cset(d, cond);
            }
        }
        if let Some(mask) = self.f.as_const(b) {
            let j = self.i(a);
            if i.op == Op::And {
                if let Some(n) = self.f.as_const(j.args[1])
                    && self.once(a)
                    && bits >= 32
                    && j.arg_count() == 2
                {
                    let n = n as u32;
                    // A field moved down, or up.
                    if j.op == Op::Lshr
                        && let Some((0, count)) = run(mask & (ty.mask() >> n))
                    {
                        let r = self.reg(j.args[0]);
                        return self.ubfm(d, r, n, n + count - 1, ty);
                    }
                    if j.op == Op::Shl
                        && let Some((low, count)) = run(mask & (ty.mask() << n))
                        && low == n
                    {
                        let r = self.reg(j.args[0]);
                        return self.ubfm(d, r, (bits - n) % bits, count - 1, ty);
                    }
                    // A rotation's field that does not wrap.
                    if j.op == Op::Rotl && ty == Ty::I32 {
                        let rotated = (mask as u32).rotate_right(n);
                        if let Some((low, count)) = run(rotated.into())
                            && let Some((to, _)) = run(mask)
                        {
                            let r = self.reg(j.args[0]);
                            if to == 0 {
                                return self.ubfm(d, r, low, low + count - 1, ty);
                            }
                            if low == 0 {
                                return self.ubfm(d, r, 32 - to, count - 1, ty);
                            }
                        }
                    }
                }
                if wide != 0 && mask == 0xffff_ffff {
                    let r = self.reg(a);
                    return self.word(0x2a00_03e0, &[(O::Def(d), RD), (O::Use(r), RM)]);
                }
            }
            if i.op == Op::Xor && mask == ty.mask() && bits >= 32 {
                let j = self.i(a);
                if j.op == Op::Xor && self.once(a) && self.f.as_const(j.args[1]).is_none() {
                    let (n, m) = (self.reg(j.args[0]), self.reg(j.args[1]));
                    return self.rrr(0x4a20_0000 | wide, d, n, m);
                }
                let (extra, m) = self.shifted(a, ty, false);
                return self.word(0x2a20_03e0 | wide | extra, &[(O::Def(d), RD), (m, RM)]);
            }
            let word = match i.op {
                Op::And => 0x1200_0000,
                Op::Or => 0x3200_0000,
                _ => 0x5200_0000,
            };
            // Bits the other operand never has may be either.
            let above = match self.width(a) {
                w if i.op == Op::And && w < 64 => !((1u64 << w) - 1),
                _ => 0,
            };
            let above = if self.clean(a) { above } else { 0 };
            let loose = logical(mask | above, wide != 0);
            if let Some(imm) = logical(mask, wide != 0).or(loose) {
                let r = self.reg(a);
                return self.rr(word | wide | imm, d, r);
            }
        }
        if i.op == Op::Or && bits >= 32 && (self.insert(a, b, ty, d) || self.insert(b, a, ty, d)) {
            return;
        }
        // An inverted operand, then a shifted one, belongs on the right.
        let inverted = |s: &Self, v: V| {
            let i = s.i(v);
            i.op == Op::Xor && s.once(v) && s.f.as_const(i.args[1]) == Some(ty.mask())
        };
        let shifts = |s: &Self, v: V| {
            let i = s.i(v);
            s.once(v)
                && bits >= 32
                && matches!(i.op, Op::Shl | Op::Lshr | Op::Ashr | Op::Rotl)
                && s.f.as_const(i.args[1]).is_some()
        };
        if (inverted(self, a) && !inverted(self, b))
            || (!inverted(self, b) && shifts(self, a) && !shifts(self, b))
        {
            std::mem::swap(&mut a, &mut b);
        }
        let mut word = match i.op {
            Op::And => 0x0a00_0000,
            Op::Or => 0x2a00_0000,
            _ => 0x4a00_0000,
        } | wide;
        if inverted(self, b) && bits >= 32 {
            word |= 1 << 21;
            b = self.i(b).args[0];
        }
        let n = self.z(a);
        let (extra, m) = self.shifted(b, ty, false);
        self.word(word | extra, &[(O::Def(d), RD), (n, RN), (m, RM)]);
    }

    /// `keep | field` where `keep` is a value masked to leave room for exactly that field.
    fn insert(&mut self, keep: V, field: V, ty: Ty, d: VReg) -> bool {
        let k = self.i(keep);
        if k.op != Op::And || !self.once(keep) || !self.once(field) {
            return false;
        }
        let Some(mask) = self.f.as_const(k.args[1]) else {
            return false;
        };
        let hole = !mask & ty.mask();
        let Some((low, count)) = run(hole) else {
            return false;
        };
        let bits = ty.bits();
        let wide = if ty == Ty::I64 { W | 1 << 22 } else { 0 };
        let g = self.i(field);
        let n = g.args[1];
        let amount = |s: &Self| s.f.as_const(n).map(|n| n as u32);
        // What fills the hole, and the bit of it that goes to the hole's lowest.
        let (source, from) = match g.op {
            Op::Shl if amount(self) == Some(low) && low + count == bits => (g.args[0], 0),
            Op::Lshr if low == 0 && amount(self).is_some_and(|n| bits - n == count) => {
                (g.args[0], bits - count)
            }
            Op::And if self.f.as_const(n) == Some(hole) => {
                let h = self.i(g.args[0]);
                let n = if h.arg_count() == 2 {
                    self.f.as_const(h.args[1])
                } else {
                    None
                };
                match (h.op, n) {
                    _ if !self.once(g.args[0]) => (g.args[0], low),
                    (Op::Shl, Some(n)) if n as u32 <= low => (h.args[0], low - n as u32),
                    (Op::Lshr, Some(n)) if n as u32 + low + count <= bits => {
                        (h.args[0], low + n as u32)
                    }
                    // Bits of a rotation that come from one run.
                    (Op::Rotl, Some(n)) if ty == Ty::I32 => {
                        let from = (low + 32 - n as u32 % 32) % 32;
                        if from + count > 32 {
                            return false;
                        }
                        (h.args[0], from)
                    }
                    _ => (g.args[0], low),
                }
            }
            _ => return false,
        };
        let mut r = self.reg(source);
        let old = self.reg(k.args[0]);
        let word = 0x3300_0000 | wide;
        if low == 0 {
            // bfxil
            self.into(word | from << 16 | (from + count - 1) << 10, d, old, r);
        } else {
            if from != 0 {
                let t = self.int();
                self.ubfm(t, r, from, bits - 1, ty);
                r = t;
            }
            self.into(word | (bits - low) << 16 | (count - 1) << 10, d, old, r);
        }
        true
    }

    fn scalar_float(&mut self, v: V, i: &Inst, d: VReg) {
        let [a, b, c] = i.args;
        let double = if i.ty == Ty::F64 { 1 << 22 } else { 0 };
        match i.op {
            Op::Fadd | Op::Fsub | Op::Fmul | Op::Fdiv => {
                let word = match i.op {
                    Op::Fadd => 0x1e20_2800,
                    Op::Fsub => 0x1e20_3800,
                    Op::Fmul => 0x1e20_0800,
                    _ => 0x1e20_1800,
                };
                let (n, m) = (self.reg(a), self.reg(b));
                self.rrr(word | double, d, n, m);
            }
            Op::Fneg | Op::Fabs => {
                let word = if i.op == Op::Fneg {
                    0x1e21_4000
                } else {
                    0x1e20_c000
                };
                let n = self.reg(a);
                self.rr(word | double, d, n);
            }
            Op::Fma => {
                let negated = |s: &Self, v: V| {
                    let i = s.i(v);
                    if i.op == Op::Fneg {
                        (i.args[0], true)
                    } else {
                        (v, false)
                    }
                };
                let (a, na) = negated(self, a);
                let (b, nb) = negated(self, b);
                let (c, nc) = negated(self, c);
                let word = match (na != nb, nc) {
                    (false, false) => 0x1f00_0000,
                    (true, false) => 0x1f00_8000,
                    (true, true) => 0x1f20_0000,
                    (false, true) => 0x1f20_8000,
                };
                let (n, m, r) = (self.reg(a), self.reg(b), self.reg(c));
                self.word(
                    word | double,
                    &[
                        (O::Def(d), RD),
                        (O::Use(n), RN),
                        (O::Use(m), RM),
                        (O::Use(r), RA),
                    ],
                );
            }
            Op::Fpext => {
                let n = self.reg(a);
                self.rr(0x1e22_c000, d, n);
            }
            Op::Fptrunc => {
                let n = self.reg(a);
                self.rr(0x1e62_4000, d, n);
            }
            Op::Sitofp => {
                let n = self.sreg(a);
                let wide = if self.f.ty(a) == Ty::I64 { W } else { 0 };
                self.rr(0x1e22_0000 | double | wide, d, n);
            }
            Op::Bitcast => {
                // Loaded for this alone: straight to the float register.
                let root = self.root(a);
                if let Some(load) = self.lone_load(root)
                    && self.f.ty(load).bits() == i.ty.bits()
                {
                    self.absorbed.insert(load, Absorbed::Float(d));
                    return;
                }
                let j = self.i(root);
                if j.op == Op::Bswap
                    && self.once(root)
                    && let Some(load) = self.lone_load(j.args[0])
                    && self.f.ty(load).bits() == i.ty.bits()
                {
                    let t = self.float();
                    self.absorbed.insert(load, Absorbed::Float(t));
                    return self.reverse_float(d, t, i.ty);
                }
                self.float_bits(d, a, i.ty.bits() == 64);
            }
            Op::Select => {
                let cond = self.flags(a);
                let (n, m) = (self.reg(b), self.reg(c));
                self.rrr(0x1e20_0c00 | double | (cond as u32) << 12, d, n, m);
            }
            Op::Lane => {
                // `root` has taken lane 0.
                let n = self.reg(a);
                self.rr(
                    if double != 0 {
                        0x5e18_0400
                    } else {
                        0x5e0c_0400
                    },
                    d,
                    n,
                );
            }
            Op::Param => {}
            _ => self.fail("operation", v),
        }
    }

    fn float_bits(&mut self, d: VReg, v: V, wide: bool) {
        let n = self.z(v);
        let word = if wide { 0x9e67_0000 } else { 0x1e27_0000 };
        self.word(word, &[(O::Def(d), RD), (n, RN)]);
    }

    fn vector(&mut self, v: V, i: &Inst, d: VReg) {
        let [a, b, c] = i.args;
        let ty = i.ty;
        let shape = arrangement(ty);
        let q = shape & Q;
        let float = matches!(ty, Ty::V2F32 | Ty::V2F64);
        match i.op {
            Op::Fadd | Op::Fsub | Op::Fmul | Op::Fdiv => {
                let word = match i.op {
                    Op::Fadd => 0x0e20_d400,
                    Op::Fsub => 0x0ea0_d400,
                    Op::Fmul => 0x2e20_dc00,
                    _ => 0x2e20_fc00,
                };
                if i.op == Op::Fmul {
                    for (n, m) in [(a, b), (b, a)] {
                        if let Some((m, lane)) = self.splat_lane(m, ty) {
                            let n = self.reg(n);
                            let word = 0x0f80_9000 | shape | lane;
                            return self.rrr(word, d, n, m);
                        }
                    }
                }
                let (n, m) = (self.reg(a), self.reg(b));
                self.rrr(word | shape, d, n, m);
            }
            Op::Fneg | Op::Fabs => {
                let word = if i.op == Op::Fneg {
                    0x2ea0_f800
                } else {
                    0x0ea0_f800
                };
                let n = self.reg(a);
                self.rr(word | shape, d, n);
            }
            Op::Fma => {
                let negated = |s: &Self, v: V| {
                    let i = s.i(v);
                    if i.op == Op::Fneg {
                        (i.args[0], true)
                    } else {
                        (v, false)
                    }
                };
                let (mut a, na) = negated(self, a);
                let (mut b, nb) = negated(self, b);
                let old = self.reg(c);
                let mut word = 0x0e20_cc00 | shape | if na != nb { 1 << 23 } else { 0 };
                if self.splat_lane(a, ty).is_some() {
                    std::mem::swap(&mut a, &mut b);
                }
                let n = self.reg(a);
                let m = if let Some((m, lane)) = self.splat_lane(b, ty) {
                    word = 0x0f80_1000 | shape | lane | if na != nb { 1 << 14 } else { 0 };
                    m
                } else {
                    self.reg(b)
                };
                self.word(
                    word,
                    &[
                        (O::Use(old), NOWHERE),
                        (O::Reuse(d, 0), RD),
                        (O::Use(n), RN),
                        (O::Use(m), RM),
                    ],
                );
            }
            Op::Fpext => {
                let n = self.reg(a);
                self.rr(0x0e61_7800, d, n);
            }
            Op::Fptrunc => {
                let n = self.reg(a);
                self.rr(0x0e61_6800, d, n);
            }
            Op::Sitofp => {
                let mut n = self.reg(a);
                if ty == Ty::V2F64 && self.f.ty(a) == Ty::V2I32 {
                    let t = self.float();
                    self.rr(0x0f20_a400, t, n);
                    n = t;
                }
                self.rr(0x0e21_d800 | shape, d, n);
            }
            Op::FptosiSat => {
                let n = self.reg(a);
                if self.f.ty(a) == Ty::V2F64 && ty == Ty::V2I32 {
                    let t = self.float();
                    self.rr(0x4ee1_b800, t, n);
                    self.rr(0x0ea1_4800, d, t);
                } else {
                    self.rr(0x0ea1_b800 | shape, d, n);
                }
            }
            Op::And | Op::Or | Op::Xor => {
                let ones = |s: &Self, v: V| {
                    s.f.as_const(v) == Some(u64::MAX) && (q == 0 || s.f.high_bits(v) == u64::MAX)
                };
                if i.op == Op::Xor && ones(self, b) {
                    let n = self.reg(a);
                    return self.rr(0x2e20_5800 | q, d, n);
                }
                let j = self.i(b);
                if i.op == Op::And && j.op == Op::Xor && self.once(b) && ones(self, j.args[1]) {
                    let (n, m) = (self.reg(a), self.reg(j.args[0]));
                    return self.rrr(0x0e60_1c00 | q, d, n, m);
                }
                let word = match i.op {
                    Op::And => 0x0e20_1c00,
                    Op::Or => 0x0ea0_1c00,
                    _ => 0x2e20_1c00,
                };
                let (n, m) = (self.reg(a), self.reg(b));
                self.rrr(word | q, d, n, m);
            }
            Op::Add | Op::Sub => {
                let word = if i.op == Op::Add {
                    0x0e20_8400
                } else {
                    0x2e20_8400
                };
                let (n, m) = (self.reg(a), self.reg(b));
                self.rrr(word | int_arrangement(ty), d, n, m);
            }
            Op::Umin | Op::Umax | Op::Smin | Op::Smax if q == 0 => {
                let word = match i.op {
                    Op::Umin => 0x2ea0_6c00,
                    Op::Umax => 0x2ea0_6400,
                    Op::Smin => 0x0ea0_6c00,
                    _ => 0x0ea0_6400,
                };
                let (n, m) = (self.reg(a), self.reg(b));
                self.rrr(word, d, n, m);
            }
            Op::Shl | Op::Lshr | Op::Ashr => {
                let bits = ty.lane().bits();
                // One amount for both lanes.
                let amount = self.f.as_const(b).filter(|&n| match q {
                    0 => n >> 32 == n & 0xffff_ffff,
                    _ => n == self.f.high_bits(b),
                });
                let amount = amount.map(|n| (n & 0xffff_ffff) as u32);
                let Some(n) = amount.filter(|&n| n > 0 && n < bits) else {
                    // By register, to the left; the other way for a negative amount.
                    let word = if i.op == Op::Ashr {
                        0x0e20_4400
                    } else {
                        0x2e20_4400
                    };
                    let (n, mut m) = (self.reg(a), self.reg(b));
                    if i.op != Op::Shl {
                        let t = self.float();
                        self.rr(0x2e20_b800 | int_arrangement(ty), t, m);
                        m = t;
                    }
                    return self.rrr(word | int_arrangement(ty), d, n, m);
                };
                let (word, imm) = match i.op {
                    Op::Shl => (0x0f00_5400, bits + n),
                    Op::Lshr => (0x2f00_0400, 2 * bits - n),
                    _ => (0x0f00_0400, 2 * bits - n),
                };
                let r = self.reg(a);
                self.rr(word | q | imm << 16, d, r);
            }
            Op::Bswap => {
                let n = self.reg(a);
                self.rr(if q == 0 { 0x2e20_0800 } else { 0x4e20_0800 }, d, n);
            }
            Op::Sext | Op::Zext => {
                let n = self.reg(a);
                self.rr(
                    if i.op == Op::Sext {
                        0x0f20_a400
                    } else {
                        0x2f20_a400
                    },
                    d,
                    n,
                );
            }
            Op::Trunc => {
                let n = self.reg(a);
                self.rr(0x0ea1_2800, d, n);
            }
            Op::Bitcast => {
                let root = self.root(a);
                if let Some(load) = self.lone_load(root)
                    && self.f.ty(load).bits() == ty.bits()
                {
                    self.absorbed.insert(load, Absorbed::Float(d));
                    return;
                }
                self.float_bits(d, a, true);
            }
            Op::Icmp(cc) => self.int_mask(cc, a, b, ty, d),
            Op::Fcmp(cc) => self.float_mask(cc, a, b, ty, d),
            Op::Select => {
                let mask = if self.f.ty(a) == Ty::I1 {
                    let cond = self.flags(a);
                    if q == 0 {
                        let (n, m) = (self.reg(b), self.reg(c));
                        return self.rrr(0x1e60_0c00 | (cond as u32) << 12, d, n, m);
                    }
                    let (t, mask) = (self.int(), self.float());
                    self.word(0xda9f_03e0 | (cond.not() as u32) << 12, &[(O::Def(t), RD)]);
                    self.rr(0x4e08_0c00, mask, t);
                    mask
                } else {
                    self.mask(a, ty)
                };
                let (n, m) = (self.reg(b), self.reg(c));
                self.word(
                    0x2e60_1c00 | q,
                    &[
                        (O::Use(mask), NOWHERE),
                        (O::Reuse(d, 0), RD),
                        (O::Use(n), RN),
                        (O::Use(m), RM),
                    ],
                );
            }
            Op::SetLane => {
                let lane = if q == 0 {
                    4 | (i.imm as u32) << 3
                } else {
                    8 | (i.imm as u32) << 4
                };
                let undefined = self.i(a).op == Op::Undef;
                let n = self.reg(b);
                if float {
                    if undefined {
                        let first = if q == 0 { 0x0e04_0400 } else { 0x4e08_0400 };
                        return self.rr(first, d, n);
                    }
                    let old = self.reg(a);
                    self.into(0x6e00_0400 | lane << 16, d, old, n);
                } else {
                    if undefined {
                        return self.splat_int(d, n, ty);
                    }
                    let old = self.reg(a);
                    self.into(0x4e00_1c00 | lane << 16, d, old, n);
                }
            }
            Op::Splat => {
                if float {
                    let j = self.i(a);
                    let (from, lane) = if j.op == Op::Lane && self.regs[a as usize].is_none() {
                        (self.reg(j.args[0]), j.imm as u32)
                    } else {
                        (self.reg(a), 0)
                    };
                    let (word, lane) = if q == 0 {
                        (0x0e00_0400, 4 | lane << 3)
                    } else {
                        (0x4e00_0400, 8 | lane << 4)
                    };
                    self.rr(word | lane << 16, d, from);
                } else {
                    let n = self.reg(a);
                    self.splat_int(d, n, ty);
                }
            }
            Op::Pack => {
                let (n, m) = (self.reg(a), self.reg(b));
                if float {
                    self.rrr(if q == 0 { 0x0e80_3800 } else { 0x4ec0_3800 }, d, n, m);
                } else {
                    let t = self.float();
                    self.rr(if q == 0 { 0x1e27_0000 } else { 0x9e67_0000 }, t, n);
                    self.into(if q == 0 { 0x4e0c_1c00 } else { 0x4e18_1c00 }, d, t, m);
                }
            }
            Op::Shuffle => {
                let (n, m) = (self.reg(a), self.reg(b));
                let size = if q == 0 { 0x0080_0000 } else { Q | 0x00c0_0000 };
                match i.imm & 3 {
                    0 => self.rrr(0x0e00_3800 | size, d, n, m),
                    3 => self.rrr(0x0e00_7800 | size, d, n, m),
                    1 => self.rrr(if q == 0 { 0x2e00_2000 } else { 0x6e00_4000 }, d, n, m),
                    _ => self.into(if q == 0 { 0x6e0c_2400 } else { 0x6e18_4400 }, d, n, m),
                }
            }
            Op::Param => {}
            _ => self.fail("operation", v),
        }
    }

    /// Both lanes from an integer register.
    fn splat_int(&mut self, d: VReg, n: VReg, ty: Ty) {
        self.rr(
            if ty.bits() == 64 {
                0x0e04_0c00
            } else {
                0x4e08_0c00
            },
            d,
            n,
        );
    }

    /// A vector whose lanes are both one lane of another: that one, and the bits that name
    /// the lane in a by-element instruction.
    fn splat_lane(&mut self, v: V, ty: Ty) -> Option<(VReg, u32)> {
        let i = self.i(v);
        let (from, lane) = match i.op {
            Op::Splat => {
                let j = self.i(i.args[0]);
                if j.op == Op::Lane {
                    (j.args[0], j.imm)
                } else {
                    (i.args[0], 0)
                }
            }
            Op::Shuffle if i.args[0] == i.args[1] && i.imm & 3 != 2 && i.imm & 3 != 1 => {
                (i.args[0], i.imm & 1)
            }
            _ => return None,
        };
        // Constants are splatted already.
        if self.regs[v as usize].is_some() || matches!(self.i(from).op, Op::Const) {
            return None;
        }
        let r = self.reg(from);
        let bit = if ty.bits() == 64 { 21 } else { 11 };
        Some((r, (lane as u32 & 1) << bit))
    }

    /// A mask with lanes as wide as `ty`'s.
    fn mask(&mut self, mask: V, ty: Ty) -> VReg {
        let r = self.reg(mask);
        let from = self.f.ty(mask).bits();
        if from == ty.bits() {
            return r;
        }
        let d = self.float();
        self.rr(
            if from == 128 {
                0x0ea1_2800
            } else {
                0x0f20_a400
            },
            d,
            r,
        );
        d
    }

    fn int_mask(&mut self, cc: Cc, a: V, b: V, ty: Ty, d: VReg) {
        let (cc, a, b) = match cc {
            Cc::Ult | Cc::Ule | Cc::Slt | Cc::Sle => (cc.swap(), b, a),
            _ => (cc, a, b),
        };
        let word = match cc {
            Cc::Ugt => 0x2e20_3400,
            Cc::Uge => 0x2e20_3c00,
            Cc::Sgt => 0x0e20_3400,
            Cc::Sge => 0x0e20_3c00,
            _ => 0x2e20_8c00,
        };
        let (n, m) = (self.reg(a), self.reg(b));
        let t = if cc == Cc::Ne { self.float() } else { d };
        self.rrr(word | int_arrangement(ty), t, n, m);
        if cc == Cc::Ne {
            self.rr(0x2e20_5800 | arrangement(ty) & Q, d, t);
        }
    }

    fn float_mask(&mut self, cc: Fcc, a: V, b: V, ty: Ty, d: VReg) {
        const EQ: u32 = 0x0e20_e400;
        const GE: u32 = 0x2e20_e400;
        const GT: u32 = 0x2ea0_e400;
        let shape = arrangement(ty);
        // Each mask one comparison makes, with its operands exchanged or not.
        let one = |bits: u8| match bits {
            Fcc::EQ => Some((EQ, false)),
            Fcc::GT => Some((GT, false)),
            Fcc::LT => Some((GT, true)),
            6 => Some((GE, false)),
            3 => Some((GE, true)),
            _ => None,
        };
        let (n, m) = (self.reg(a), self.reg(b));
        let not = 0x2e20_5800 | shape & Q;
        let make = |s: &mut Self, (word, swap): (u32, bool), d: VReg| {
            let (n, m) = if swap { (m, n) } else { (n, m) };
            s.rrr(word | shape, d, n, m);
        };
        if let Some(how) = one(cc.0) {
            return make(self, how, d);
        }
        if let Some(how) = one(cc.not().0) {
            let t = self.float();
            make(self, how, t);
            return self.rr(not, d, t);
        }
        // Ordered: less, or greater or equal. Unequal: less or greater.
        let inverted = cc.0 & Fcc::UN != 0;
        let ordered = if inverted { cc.not().0 } else { cc.0 };
        let second = if ordered & Fcc::EQ != 0 { GE } else { GT };
        let (t, u) = (self.float(), self.float());
        make(self, (GT, true), t);
        make(self, (second, false), u);
        if inverted {
            let w = self.float();
            self.rrr(0x0ea0_1c00 | shape & Q, w, t, u);
            self.rr(not, d, w);
        } else {
            self.rrr(0x0ea0_1c00 | shape & Q, d, t, u);
        }
    }
}
