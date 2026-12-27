//! Minimal aarch64 instruction encoder for the opt-in template JIT.

/// General-purpose register indices (0..=30, plus 31 = XZR/WZR or SP depending on opcode).
pub(crate) const X0: u8 = 0;
pub(crate) const X1: u8 = 1;
pub(crate) const X2: u8 = 2;
pub(crate) const X3: u8 = 3;
pub(crate) const X4: u8 = 4;
pub(crate) const X5: u8 = 5;
pub(crate) const X6: u8 = 6;
pub(crate) const X7: u8 = 7;
pub(crate) const X8: u8 = 8;
pub(crate) const X9: u8 = 9;
pub(crate) const X10: u8 = 10;
pub(crate) const X11: u8 = 11;
pub(crate) const X12: u8 = 12;
pub(crate) const X13: u8 = 13;
pub(crate) const X14: u8 = 14;
pub(crate) const X15: u8 = 15;
pub(crate) const X16: u8 = 16;
pub(crate) const X17: u8 = 17;
pub(crate) const X19: u8 = 19;
pub(crate) const X20: u8 = 20;
pub(crate) const X21: u8 = 21;
pub(crate) const X22: u8 = 22;
pub(crate) const X23: u8 = 23;
pub(crate) const X24: u8 = 24;
pub(crate) const X25: u8 = 25;
pub(crate) const X26: u8 = 26;
pub(crate) const X27: u8 = 27;
pub(crate) const X28: u8 = 28;
pub(crate) const X29: u8 = 29;
pub(crate) const X30: u8 = 30;
pub(crate) const ZR: u8 = 31;
pub(crate) const SP: u8 = 31;

/// aarch64 condition codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Cond {
    Eq = 0b0000,
    Ne = 0b0001,
    Cs = 0b0010, // HS (unsigned >=)
    Cc = 0b0011, // LO (unsigned <)
    Vs = 0b0110,
    Hi = 0b1000, // unsigned >
    Ls = 0b1001, // unsigned <=
    Ge = 0b1010, // signed >=
    Lt = 0b1011, // signed <
    Gt = 0b1100, // signed >
    Le = 0b1101, // signed <=
}

impl Cond {
    #[inline]
    pub(crate) const fn invert(self) -> u8 {
        (self as u8) ^ 1
    }
}

/// Shift type for shifted-register ALU instructions.
#[derive(Clone, Copy, Debug)]
#[repr(u32)]
pub(crate) enum Shift {
    Lsl = 0b00,
    Lsr = 0b01,
}

/// Forward/backward branch target handle within a single emitted block.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Label(usize);

#[derive(Clone, Copy)]
enum FixupKind {
    B26,
    Cond19,
    Tbz14,
}

#[derive(Clone, Copy)]
struct Fixup {
    pos: usize,
    label: Label,
    kind: FixupKind,
}

/// Encode a 32-bit contiguous-ones bitmask immediate as `(immr, imms)` for `N = 0`.
pub(crate) fn encode_bitmask32(val: u32) -> Option<(u32, u32)> {
    if val == 0 || val == u32::MAX {
        return None;
    }
    let ones = val.count_ones();
    let canonical = (1u32 << ones) - 1;
    for immr in 0..32u32 {
        if canonical.rotate_right(immr) == val {
            return Some((immr, ones - 1));
        }
    }
    None
}

/// Simple growable aarch64 instruction buffer with label patching.
pub(crate) struct Assembler {
    code: Vec<u32>,
    labels: Vec<Option<usize>>,
    fixups: Vec<Fixup>,
}

impl Assembler {
    pub(crate) fn new() -> Self {
        Self {
            code: Vec::with_capacity(256),
            labels: Vec::new(),
            fixups: Vec::new(),
        }
    }

    pub(crate) fn label(&mut self) -> Label {
        let id = self.labels.len();
        self.labels.push(None);
        Label(id)
    }

    pub(crate) fn pos(&self) -> usize {
        self.code.len()
    }

    pub(crate) fn nop(&mut self) {
        self.emit(0xd503_201f);
    }

    pub(crate) fn b_rel_words(&mut self, delta_words: isize) {
        let word = encode_b26(delta_words).expect("B26 relative target out of range");
        self.emit(word);
    }

    pub(crate) fn b_cond_rel_words(&mut self, cond: Cond, delta_words: isize) {
        assert!(
            (-(1 << 18)..(1 << 18)).contains(&delta_words),
            "Cond19 relative target out of range"
        );
        self.emit(
            (0b01010100 << 24) | (((delta_words as u32) & 0x7ffff) << 5) | u32::from(cond as u8),
        );
    }

    pub(crate) fn bind(&mut self, label: Label) {
        assert!(self.labels[label.0].is_none(), "label bound twice");
        self.labels[label.0] = Some(self.code.len());
    }

    pub(crate) fn finish(mut self) -> Vec<u32> {
        for fixup in self.fixups {
            let target = self.labels[fixup.label.0].expect("unbound JIT label");
            let delta = target as isize - fixup.pos as isize;
            let word = &mut self.code[fixup.pos];
            match fixup.kind {
                FixupKind::B26 => {
                    assert!(
                        (-(1 << 25)..(1 << 25)).contains(&delta),
                        "B26 target out of range"
                    );
                    *word |= (delta as u32) & 0x03ff_ffff;
                }
                FixupKind::Cond19 => {
                    assert!(
                        (-(1 << 18)..(1 << 18)).contains(&delta),
                        "Cond19 target out of range"
                    );
                    *word |= ((delta as u32) & 0x7ffff) << 5;
                }
                FixupKind::Tbz14 => {
                    assert!(
                        (-(1 << 13)..(1 << 13)).contains(&delta),
                        "Tbz14 target out of range"
                    );
                    *word |= ((delta as u32) & 0x3fff) << 5;
                }
            }
        }
        self.code
    }

    pub(crate) fn finish_bytes(self) -> Vec<u8> {
        let words = self.finish();
        let mut bytes = Vec::with_capacity(words.len() * 4);
        for word in words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    #[inline]
    fn emit(&mut self, word: u32) {
        self.code.push(word);
    }

    // --- SIMD and floating point ---

    /// A vector or scalar floating-point instruction from its word with the registers zero.
    /// `rm` is zero where the instruction has none.
    pub(crate) fn simd(&mut self, base: u32, rd: u8, rn: u8, rm: u8) {
        self.emit(base | (u32::from(rm) << 16) | (u32::from(rn) << 5) | u32::from(rd));
    }

    /// Load or store a vector register of `size` bytes at an unsigned scaled offset.
    pub(crate) fn simd_memory(&mut self, base: u32, vt: u8, rn: u8, byte_off: u32, size: u32) {
        assert!(byte_off.is_multiple_of(size) && byte_off / size < 4096);
        self.emit(base | ((byte_off / size) << 10) | (u32::from(rn) << 5) | u32::from(vt));
    }

    // --- Move wide immediates ---

    pub(crate) fn movz32(&mut self, rd: u8, imm16: u16, hw: u32) {
        assert!(hw < 2);
        self.emit((0b10_100101 << 23) | (hw << 21) | (u32::from(imm16) << 5) | u32::from(rd));
    }

    pub(crate) fn movk32(&mut self, rd: u8, imm16: u16, hw: u32) {
        assert!(hw < 2);
        self.emit((0b11_100101 << 23) | (hw << 21) | (u32::from(imm16) << 5) | u32::from(rd));
    }

    pub(crate) fn movz64(&mut self, rd: u8, imm16: u16, hw: u32) {
        assert!(hw < 4);
        self.emit(
            (1 << 31) | (0b10_100101 << 23) | (hw << 21) | (u32::from(imm16) << 5) | u32::from(rd),
        );
    }

    pub(crate) fn movk64(&mut self, rd: u8, imm16: u16, hw: u32) {
        assert!(hw < 4);
        self.emit(
            (1 << 31) | (0b11_100101 << 23) | (hw << 21) | (u32::from(imm16) << 5) | u32::from(rd),
        );
    }

    pub(crate) fn mov_imm32(&mut self, rd: u8, val: u32) {
        let lo = val as u16;
        let hi = (val >> 16) as u16;
        if hi == 0 {
            self.movz32(rd, lo, 0);
        } else if lo == 0 {
            self.movz32(rd, hi, 1);
        } else {
            self.movz32(rd, lo, 0);
            self.movk32(rd, hi, 1);
        }
    }

    pub(crate) fn mov_imm64(&mut self, rd: u8, val: u64) {
        let chunks = [
            val as u16,
            (val >> 16) as u16,
            (val >> 32) as u16,
            (val >> 48) as u16,
        ];
        let mut started = false;
        for (hw, &chunk) in chunks.iter().enumerate() {
            if chunk != 0 {
                if !started {
                    self.movz64(rd, chunk, hw as u32);
                    started = true;
                } else {
                    self.movk64(rd, chunk, hw as u32);
                }
            }
        }
        if !started {
            self.movz64(rd, 0, 0);
        }
    }

    // --- Load / Store unsigned immediate offset ---

    pub(crate) fn ldrb_uoff(&mut self, rt: u8, rn: u8, byte_off: u32) {
        assert!(byte_off < 4096);
        self.emit((0b00_1110_0101 << 22) | (byte_off << 10) | (u32::from(rn) << 5) | u32::from(rt));
    }

    #[cfg(feature = "play-layout")]
    pub(crate) fn strb_uoff(&mut self, rt: u8, rn: u8, byte_off: u32) {
        assert!(byte_off < 4096);
        self.emit((0b00_1110_0100 << 22) | (byte_off << 10) | (u32::from(rn) << 5) | u32::from(rt));
    }

    pub(crate) fn ldr32_uoff(&mut self, rt: u8, rn: u8, byte_off: u32) {
        assert!(byte_off.is_multiple_of(4) && byte_off / 4 < 4096);
        self.emit(
            (0b10_1110_0101 << 22) | ((byte_off / 4) << 10) | (u32::from(rn) << 5) | u32::from(rt),
        );
    }

    pub(crate) fn str32_uoff(&mut self, rt: u8, rn: u8, byte_off: u32) {
        assert!(byte_off.is_multiple_of(4) && byte_off / 4 < 4096);
        self.emit(
            (0b10_1110_0100 << 22) | ((byte_off / 4) << 10) | (u32::from(rn) << 5) | u32::from(rt),
        );
    }

    pub(crate) fn ldr64_uoff(&mut self, rt: u8, rn: u8, byte_off: u32) {
        assert!(byte_off.is_multiple_of(8) && byte_off / 8 < 4096);
        self.emit(
            (0b11_1110_0101 << 22) | ((byte_off / 8) << 10) | (u32::from(rn) << 5) | u32::from(rt),
        );
    }

    pub(crate) fn str64_uoff(&mut self, rt: u8, rn: u8, byte_off: u32) {
        assert!(byte_off.is_multiple_of(8) && byte_off / 8 < 4096);
        self.emit(
            (0b11_1110_0100 << 22) | ((byte_off / 8) << 10) | (u32::from(rn) << 5) | u32::from(rt),
        );
    }

    /// Load a `u8` at an arbitrary byte offset from `rn`, using `scratch` when `offset >= 4096`.
    pub(crate) fn load_u8_offset(&mut self, rt: u8, rn: u8, byte_off: u32, scratch: u8) {
        if byte_off < 4096 {
            self.ldrb_uoff(rt, rn, byte_off);
        } else {
            self.mov_imm32(scratch, byte_off);
            self.ldrb_reg(rt, rn, scratch);
        }
    }

    // --- Load / Store register offset `[xn, xm]` ---

    fn ld_st_reg(&mut self, size: u32, opc: u32, scale: u32, rt: u8, rn: u8, rm: u8) {
        self.emit(
            (size << 30)
                | (0b11_1000 << 24)
                | (opc << 22)
                | (1 << 21)
                | (u32::from(rm) << 16)
                | (0b011 << 13)
                | (scale << 12)
                | (0b10 << 10)
                | (u32::from(rn) << 5)
                | u32::from(rt),
        );
    }

    pub(crate) fn ldrb_reg(&mut self, rt: u8, rn: u8, rm: u8) {
        self.ld_st_reg(0b00, 0b01, 0, rt, rn, rm);
    }

    pub(crate) fn strb_reg(&mut self, rt: u8, rn: u8, rm: u8) {
        self.ld_st_reg(0b00, 0b00, 0, rt, rn, rm);
    }

    pub(crate) fn ldrh_reg(&mut self, rt: u8, rn: u8, rm: u8) {
        self.ld_st_reg(0b01, 0b01, 0, rt, rn, rm);
    }

    pub(crate) fn strh_reg(&mut self, rt: u8, rn: u8, rm: u8) {
        self.ld_st_reg(0b01, 0b00, 0, rt, rn, rm);
    }

    pub(crate) fn ldr32_reg(&mut self, rt: u8, rn: u8, rm: u8) {
        self.ld_st_reg(0b10, 0b01, 0, rt, rn, rm);
    }

    pub(crate) fn str32_reg(&mut self, rt: u8, rn: u8, rm: u8) {
        self.ld_st_reg(0b10, 0b00, 0, rt, rn, rm);
    }

    pub(crate) fn ldr64_reg(&mut self, rt: u8, rn: u8, rm: u8) {
        self.ld_st_reg(0b11, 0b01, 0, rt, rn, rm);
    }

    pub(crate) fn str64_reg(&mut self, rt: u8, rn: u8, rm: u8) {
        self.ld_st_reg(0b11, 0b00, 0, rt, rn, rm);
    }

    /// Load a `u64` at an arbitrary 8-byte-aligned offset from `rn`, using `scratch` when the
    /// offset does not fit the scaled immediate form.
    pub(crate) fn load_u64_offset(&mut self, rt: u8, rn: u8, byte_off: u32, scratch: u8) {
        if byte_off.is_multiple_of(8) && byte_off / 8 < 4096 {
            self.ldr64_uoff(rt, rn, byte_off);
        } else {
            self.mov_imm32(scratch, byte_off);
            self.ldr64_reg(rt, rn, scratch);
        }
    }

    pub(crate) fn ldr64_reg_lsl3(&mut self, rt: u8, rn: u8, rm: u8) {
        self.ld_st_reg(0b11, 0b01, 1, rt, rn, rm);
    }

    pub(crate) fn str64_reg_lsl3(&mut self, rt: u8, rn: u8, rm: u8) {
        self.ld_st_reg(0b11, 0b00, 1, rt, rn, rm);
    }

    // --- Load / Store Pair (64-bit) ---

    fn stp_ldp_64(&mut self, mode: u32, load: u32, rt: u8, rt2: u8, rn: u8, byte_off: i32) {
        assert!(byte_off % 8 == 0);
        let imm7 = byte_off / 8;
        assert!((-64..=63).contains(&imm7));
        self.emit(
            (0b10_1010 << 26)
                | (mode << 23)
                | (load << 22)
                | (((imm7 as u32) & 0x7f) << 15)
                | (u32::from(rt2) << 10)
                | (u32::from(rn) << 5)
                | u32::from(rt),
        );
    }

    pub(crate) fn stp64_pre(&mut self, rt: u8, rt2: u8, rn: u8, byte_off: i32) {
        self.stp_ldp_64(0b011, 0, rt, rt2, rn, byte_off);
    }

    pub(crate) fn stp64_off(&mut self, rt: u8, rt2: u8, rn: u8, byte_off: i32) {
        self.stp_ldp_64(0b010, 0, rt, rt2, rn, byte_off);
    }

    pub(crate) fn ldp64_post(&mut self, rt: u8, rt2: u8, rn: u8, byte_off: i32) {
        self.stp_ldp_64(0b001, 1, rt, rt2, rn, byte_off);
    }

    pub(crate) fn ldp64_off(&mut self, rt: u8, rt2: u8, rn: u8, byte_off: i32) {
        self.stp_ldp_64(0b010, 1, rt, rt2, rn, byte_off);
    }

    pub(crate) fn ldp32_off(&mut self, rt: u8, rt2: u8, rn: u8, byte_off: i32) {
        assert!(byte_off % 4 == 0);
        let imm7 = byte_off / 4;
        assert!((-64..=63).contains(&imm7));
        self.emit(
            (0b00_1010 << 26)
                | (0b010 << 23)
                | (1 << 22)
                | (((imm7 as u32) & 0x7f) << 15)
                | (u32::from(rt2) << 10)
                | (u32::from(rn) << 5)
                | u32::from(rt),
        );
    }

    // --- Add / Sub immediate ---

    fn add_sub_imm(&mut self, sf: u32, op: u32, s: u32, rd: u8, rn: u8, imm12: u32) {
        assert!(imm12 < 4096);
        self.emit(
            (sf << 31)
                | (op << 30)
                | (s << 29)
                | (0b100010 << 23)
                | (imm12 << 10)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    pub(crate) fn add32_imm(&mut self, rd: u8, rn: u8, imm12: u32) {
        self.add_sub_imm(0, 0, 0, rd, rn, imm12);
    }

    pub(crate) fn adds32_imm(&mut self, rd: u8, rn: u8, imm12: u32) {
        self.add_sub_imm(0, 0, 1, rd, rn, imm12);
    }

    pub(crate) fn add64_imm(&mut self, rd: u8, rn: u8, imm12: u32) {
        self.add_sub_imm(1, 0, 0, rd, rn, imm12);
    }

    pub(crate) fn sub64_imm(&mut self, rd: u8, rn: u8, imm12: u32) {
        self.add_sub_imm(1, 1, 0, rd, rn, imm12);
    }

    pub(crate) fn sub32_imm(&mut self, rd: u8, rn: u8, imm12: u32) {
        self.add_sub_imm(0, 1, 0, rd, rn, imm12);
    }

    pub(crate) fn subs32_imm(&mut self, rd: u8, rn: u8, imm12: u32) {
        self.add_sub_imm(0, 1, 1, rd, rn, imm12);
    }

    pub(crate) fn cmp32_imm(&mut self, rn: u8, imm12: u32) {
        self.add_sub_imm(0, 1, 1, ZR, rn, imm12);
    }

    pub(crate) fn cmn32_imm(&mut self, rn: u8, imm12: u32) {
        self.add_sub_imm(0, 0, 1, ZR, rn, imm12);
    }

    pub(crate) fn cmn64_imm(&mut self, rn: u8, imm12: u32) {
        self.add_sub_imm(1, 0, 1, ZR, rn, imm12);
    }

    // --- Add / Sub shifted register ---

    fn add_sub_reg(&mut self, sf: u32, op: u32, s: u32, rd: u8, rn: u8, rm: u8) {
        self.emit(
            (sf << 31)
                | (op << 30)
                | (s << 29)
                | (0b01011 << 24)
                | (u32::from(rm) << 16)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    pub(crate) fn add32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.add_sub_reg(0, 0, 0, rd, rn, rm);
    }

    pub(crate) fn add64(&mut self, rd: u8, rn: u8, rm: u8) {
        self.add_sub_reg(1, 0, 0, rd, rn, rm);
    }

    pub(crate) fn add64_lsl(&mut self, rd: u8, rn: u8, rm: u8, shift: u32) {
        assert!(shift < 64);
        self.emit(
            (1 << 31)
                | (0b01011 << 24)
                | (u32::from(rm) << 16)
                | (shift << 10)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    pub(crate) fn adds32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.add_sub_reg(0, 0, 1, rd, rn, rm);
    }

    pub(crate) fn sub64(&mut self, rd: u8, rn: u8, rm: u8) {
        self.add_sub_reg(1, 1, 0, rd, rn, rm);
    }

    pub(crate) fn sub32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.add_sub_reg(0, 1, 0, rd, rn, rm);
    }

    pub(crate) fn subs32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.add_sub_reg(0, 1, 1, rd, rn, rm);
    }

    pub(crate) fn cmp32(&mut self, rn: u8, rm: u8) {
        self.subs32(ZR, rn, rm);
    }

    pub(crate) fn cmp64(&mut self, rn: u8, rm: u8) {
        self.add_sub_reg(1, 1, 1, ZR, rn, rm);
    }

    pub(crate) fn neg32(&mut self, rd: u8, rm: u8) {
        self.sub32(rd, ZR, rm);
    }

    // --- Add / Sub with carry ---

    pub(crate) fn adcs32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.emit(
            (1 << 29)
                | (0b11010000 << 21)
                | (u32::from(rm) << 16)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    pub(crate) fn sbcs32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.emit(
            (1 << 30)
                | (1 << 29)
                | (0b11010000 << 21)
                | (u32::from(rm) << 16)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    // --- Logical shifted register ---

    #[allow(clippy::too_many_arguments)]
    fn logic_reg(
        &mut self,
        sf: u32,
        opc: u32,
        shift: Shift,
        invert: u32,
        rd: u8,
        rn: u8,
        rm: u8,
        amount: u32,
    ) {
        assert!(amount < if sf == 1 { 64 } else { 32 });
        self.emit(
            (sf << 31)
                | (opc << 29)
                | (0b01010 << 24)
                | ((shift as u32) << 22)
                | (invert << 21)
                | (u32::from(rm) << 16)
                | (amount << 10)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    pub(crate) fn and32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.logic_reg(0, 0b00, Shift::Lsl, 0, rd, rn, rm, 0);
    }

    pub(crate) fn bic32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.logic_reg(0, 0b00, Shift::Lsl, 1, rd, rn, rm, 0);
    }

    pub(crate) fn orr32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.logic_reg(0, 0b01, Shift::Lsl, 0, rd, rn, rm, 0);
    }

    pub(crate) fn orr64(&mut self, rd: u8, rn: u8, rm: u8) {
        self.logic_reg(1, 0b01, Shift::Lsl, 0, rd, rn, rm, 0);
    }

    pub(crate) fn orr32_shifted(&mut self, rd: u8, rn: u8, rm: u8, shift: Shift, amount: u32) {
        self.logic_reg(0, 0b01, shift, 0, rd, rn, rm, amount);
    }

    pub(crate) fn orn32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.logic_reg(0, 0b01, Shift::Lsl, 1, rd, rn, rm, 0);
    }

    pub(crate) fn eor32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.logic_reg(0, 0b10, Shift::Lsl, 0, rd, rn, rm, 0);
    }

    pub(crate) fn eon32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.logic_reg(0, 0b10, Shift::Lsl, 1, rd, rn, rm, 0);
    }

    pub(crate) fn mov32(&mut self, rd: u8, rm: u8) {
        self.orr32(rd, ZR, rm);
    }

    pub(crate) fn mov64(&mut self, rd: u8, rm: u8) {
        self.logic_reg(1, 0b01, Shift::Lsl, 0, rd, ZR, rm, 0);
    }

    pub(crate) fn mvn32(&mut self, rd: u8, rm: u8) {
        self.orn32(rd, ZR, rm);
    }

    // --- Logical immediate (32-bit contiguous-ones bitmasks) ---

    fn logic_imm32(&mut self, opc: u32, rd: u8, rn: u8, val: u32) {
        let (immr, imms) = encode_bitmask32(val).expect("value is not a 32-bit bitmask immediate");
        self.emit(
            (opc << 29)
                | (0b100100 << 23)
                | (immr << 16)
                | (imms << 10)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    pub(crate) fn and32_imm(&mut self, rd: u8, rn: u8, val: u32) {
        assert_ne!(rd, SP);
        self.logic_imm32(0b00, rd, rn, val);
    }

    pub(crate) fn orr32_imm(&mut self, rd: u8, rn: u8, val: u32) {
        assert_ne!(rd, SP);
        self.logic_imm32(0b01, rd, rn, val);
    }

    pub(crate) fn eor32_imm(&mut self, rd: u8, rn: u8, val: u32) {
        assert_ne!(rd, SP);
        self.logic_imm32(0b10, rd, rn, val);
    }

    pub(crate) fn tst32_imm(&mut self, rn: u8, val: u32) {
        self.logic_imm32(0b11, ZR, rn, val);
    }

    // --- Multiply / Divide / Variable shift / 1-source ---

    pub(crate) fn mul32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.emit(
            (0b00_1101_1000 << 21)
                | (u32::from(rm) << 16)
                | (u32::from(ZR) << 10)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    pub(crate) fn smull(&mut self, rd: u8, rn: u8, rm: u8) {
        self.emit(
            (1 << 31)
                | (0b00_1101_1001 << 21)
                | (u32::from(rm) << 16)
                | (u32::from(ZR) << 10)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    pub(crate) fn umull(&mut self, rd: u8, rn: u8, rm: u8) {
        self.emit(
            (1 << 31)
                | (0b00_1101_1101 << 21)
                | (u32::from(rm) << 16)
                | (u32::from(ZR) << 10)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    fn dp2(&mut self, sf: u32, opcode: u32, rd: u8, rn: u8, rm: u8) {
        self.emit(
            (sf << 31)
                | (0b00_11010110 << 21)
                | (u32::from(rm) << 16)
                | (opcode << 10)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    pub(crate) fn udiv32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.dp2(0, 0b000010, rd, rn, rm);
    }

    pub(crate) fn sdiv32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.dp2(0, 0b000011, rd, rn, rm);
    }

    pub(crate) fn lslv64(&mut self, rd: u8, rn: u8, rm: u8) {
        self.dp2(1, 0b001000, rd, rn, rm);
    }

    pub(crate) fn lsrv32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.dp2(0, 0b001001, rd, rn, rm);
    }

    pub(crate) fn lsrv64(&mut self, rd: u8, rn: u8, rm: u8) {
        self.dp2(1, 0b001001, rd, rn, rm);
    }

    pub(crate) fn asrv64(&mut self, rd: u8, rn: u8, rm: u8) {
        self.dp2(1, 0b001010, rd, rn, rm);
    }

    pub(crate) fn rorv32(&mut self, rd: u8, rn: u8, rm: u8) {
        self.dp2(0, 0b001011, rd, rn, rm);
    }

    fn dp1(&mut self, sf: u32, opcode: u32, rd: u8, rn: u8) {
        self.emit(
            (sf << 31)
                | (0b10_11010110 << 21)
                | (opcode << 10)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    pub(crate) fn rev16_32(&mut self, rd: u8, rn: u8) {
        self.dp1(0, 0b000001, rd, rn);
    }

    pub(crate) fn rev32(&mut self, rd: u8, rn: u8) {
        self.dp1(0, 0b000010, rd, rn);
    }

    /// Swap the bytes of each half of a 64-bit register.
    pub(crate) fn rev32_64(&mut self, rd: u8, rn: u8) {
        self.emit(0xdac0_0800 | (u32::from(rn) << 5) | u32::from(rd));
    }

    pub(crate) fn rev64(&mut self, rd: u8, rn: u8) {
        self.emit(0xdac0_0c00 | (u32::from(rn) << 5) | u32::from(rd));
    }

    pub(crate) fn clz32(&mut self, rd: u8, rn: u8) {
        self.dp1(0, 0b000100, rd, rn);
    }

    // --- Bitfield & Extract ---

    fn bitfield(&mut self, sf: u32, opc: u32, immr: u32, imms: u32, rd: u8, rn: u8) {
        self.emit(
            (sf << 31)
                | (opc << 29)
                | (0b100110 << 23)
                | (sf << 22)
                | (immr << 16)
                | (imms << 10)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    pub(crate) fn sxtb32(&mut self, rd: u8, rn: u8) {
        self.bitfield(0, 0b00, 0, 7, rd, rn);
    }

    pub(crate) fn sxth32(&mut self, rd: u8, rn: u8) {
        self.bitfield(0, 0b00, 0, 15, rd, rn);
    }

    pub(crate) fn sxtw64(&mut self, rd: u8, rn: u8) {
        self.bitfield(1, 0b00, 0, 31, rd, rn);
    }

    pub(crate) fn asr32_imm(&mut self, rd: u8, rn: u8, shift: u32) {
        assert!((1..=31).contains(&shift));
        self.bitfield(0, 0b00, shift, 31, rd, rn);
    }

    pub(crate) fn lsl32_imm(&mut self, rd: u8, rn: u8, shift: u32) {
        assert!((1..=31).contains(&shift));
        self.bitfield(0, 0b10, 32 - shift, 31 - shift, rd, rn);
    }

    pub(crate) fn lsr32_imm(&mut self, rd: u8, rn: u8, shift: u32) {
        assert!((1..=31).contains(&shift));
        self.bitfield(0, 0b10, shift, 31, rd, rn);
    }

    pub(crate) fn lsr64_imm(&mut self, rd: u8, rn: u8, shift: u32) {
        assert!((1..=63).contains(&shift));
        self.bitfield(1, 0b10, shift, 63, rd, rn);
    }

    pub(crate) fn ubfx32(&mut self, rd: u8, rn: u8, lsb: u32, width: u32) {
        assert!(width >= 1 && lsb + width <= 32);
        self.bitfield(0, 0b10, lsb, lsb + width - 1, rd, rn);
    }

    pub(crate) fn bfi32(&mut self, rd: u8, rn: u8, lsb: u32, width: u32) {
        assert!(width >= 1 && lsb + width <= 32);
        let immr = (32 - lsb) & 31;
        let imms = width - 1;
        self.bitfield(0, 0b01, immr, imms, rd, rn);
    }

    pub(crate) fn ror32_imm(&mut self, rd: u8, rn: u8, shift: u32) {
        assert!(shift < 32);
        self.emit(
            (0b00_1001_1100 << 21)
                | (u32::from(rn) << 16)
                | (shift << 10)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    // --- Conditional Select ---

    pub(crate) fn csel32(&mut self, rd: u8, rn: u8, rm: u8, cond: Cond) {
        self.emit(
            (0b00_11010100 << 21)
                | (u32::from(rm) << 16)
                | (u32::from(cond as u8) << 12)
                | (u32::from(rn) << 5)
                | u32::from(rd),
        );
    }

    pub(crate) fn cset32(&mut self, rd: u8, cond: Cond) {
        self.emit(
            (0b00_11010100 << 21)
                | (u32::from(ZR) << 16)
                | (u32::from(cond.invert()) << 12)
                | (0b01 << 10)
                | (u32::from(ZR) << 5)
                | u32::from(rd),
        );
    }

    // --- Branches ---

    pub(crate) fn b(&mut self, label: Label) {
        let pos = self.code.len();
        self.emit(0b000101 << 26);
        self.fixups.push(Fixup {
            pos,
            label,
            kind: FixupKind::B26,
        });
    }

    pub(crate) fn b_cond(&mut self, cond: Cond, label: Label) {
        let pos = self.code.len();
        self.emit((0b01010100 << 24) | u32::from(cond as u8));
        self.fixups.push(Fixup {
            pos,
            label,
            kind: FixupKind::Cond19,
        });
    }

    pub(crate) fn cbz32(&mut self, rt: u8, label: Label) {
        let pos = self.code.len();
        self.emit((0b011_0100 << 24) | u32::from(rt));
        self.fixups.push(Fixup {
            pos,
            label,
            kind: FixupKind::Cond19,
        });
    }

    pub(crate) fn cbz64(&mut self, rt: u8, label: Label) {
        let pos = self.code.len();
        self.emit((1 << 31) | (0b011_0100 << 24) | u32::from(rt));
        self.fixups.push(Fixup {
            pos,
            label,
            kind: FixupKind::Cond19,
        });
    }

    pub(crate) fn cbnz32(&mut self, rt: u8, label: Label) {
        let pos = self.code.len();
        self.emit((0b011_0101 << 24) | u32::from(rt));
        self.fixups.push(Fixup {
            pos,
            label,
            kind: FixupKind::Cond19,
        });
    }

    pub(crate) fn cbnz64(&mut self, rt: u8, label: Label) {
        let pos = self.code.len();
        self.emit((1 << 31) | (0b011_0101 << 24) | u32::from(rt));
        self.fixups.push(Fixup {
            pos,
            label,
            kind: FixupKind::Cond19,
        });
    }

    pub(crate) fn tbz(&mut self, rt: u8, bit: u32, label: Label) {
        assert!(bit < 32);
        let pos = self.code.len();
        self.emit((0b011_0110 << 24) | (bit << 19) | u32::from(rt));
        self.fixups.push(Fixup {
            pos,
            label,
            kind: FixupKind::Tbz14,
        });
    }

    pub(crate) fn tbnz(&mut self, rt: u8, bit: u32, label: Label) {
        assert!(bit < 32);
        let pos = self.code.len();
        self.emit((0b011_0111 << 24) | (bit << 19) | u32::from(rt));
        self.fixups.push(Fixup {
            pos,
            label,
            kind: FixupKind::Tbz14,
        });
    }

    /// Put the address after the next instruction into `rd`.
    pub(crate) fn adr_after_next(&mut self, rd: u8) {
        self.emit(0x1000_0040 | u32::from(rd));
    }

    pub(crate) fn br(&mut self, rn: u8) {
        self.emit(0xd61f_0000 | (u32::from(rn) << 5));
    }

    pub(crate) fn blr(&mut self, rn: u8) {
        self.emit(0xd63f_0000 | (u32::from(rn) << 5));
    }

    pub(crate) fn ret(&mut self) {
        self.emit(0xd65f_03c0);
    }
}

/// Encode an unconditional PC-relative branch (`B`) of `delta_words` 32-bit instructions,
/// returning `None` if out of the `±128 MiB` range.
pub(crate) fn encode_b26(delta_words: isize) -> Option<u32> {
    if (-(1 << 25)..(1 << 25)).contains(&delta_words) {
        Some((0b000101 << 26) | ((delta_words as u32) & 0x03ff_ffff))
    } else {
        None
    }
}
