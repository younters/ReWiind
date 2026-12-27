#![cfg_attr(test, allow(clippy::unwrap_used))]

//! Proven singles in Play v2 (spec 05): project-assembled programs on the default build and
//! on Play v2, full and compact tiers, native and WebAssembly, must store the same words.
//! Each case puts a wide double where a wrongly assumed single would round it first: across a
//! back edge, at a join, after an interrupt, an indirect callee or undiscovered code, at an
//! interior entry, after a suppressed write, through fsel, ps_sum0 and ps_sum1, and in
//! subnormal and fused arithmetic across an internal edge. NaN cases check that held and
//! copied lanes keep their exact bits, including the lane ps_sum0/ps_sum1 copy from C. The
//! program compares its stored words itself and parks with r1 = 42 only when every
//! comparison held; a failure parks at that comparison.

#[allow(dead_code)]
mod common;

use common::{Scratch, d, fixture_with_data_address, load_word, mtspr, x};
use std::{collections::BTreeMap, fs, path::Path, process::Command};

const DATA: u32 = 0x8000_4000;
/// W = 1 + 2^-30, a double that is not a single.
const W: u64 = 0x3ff0_0000_0040_0000;
/// S = 2^-24. W + S rounds to `0x3F800001`. Rounding W to single first gives `0x3F800000`.
const S: u32 = 0x3380_0000;
const ONE: u32 = 0x3f80_0000;
const SUM_WIDE: u32 = 0x3f80_0001;

// Data offsets from r4.
const D_W: i32 = 0;
const D_S: i32 = 8;
const D_ONE: i32 = 12;
const D_NAN: i32 = 16;
const D_ZERO: i32 = 20;
const D_QNAN: i32 = 24;
const D_SNAN: i32 = 32;
const D_SUB1: i32 = 36;
const D_SUB3: i32 = 40;
const D_HALF: i32 = 44;
const D_A: i32 = 48;
const D_C: i32 = 52;
const D_B: i32 = 56;
const D_NEG_B: i32 = 60;
const D_FOUR: i32 = 64;
const D_STUB: i32 = 68;
const D_RESUME: i32 = 72;
const D_SCRATCH: i32 = 80;
const STUB: usize = 768;

fn a_form(op: u32, d: u32, a: u32, b: u32, c: u32, xo: u32) -> u32 {
    (op << 26) | (d << 21) | (a << 16) | (b << 11) | (c << 6) | (xo << 1)
}

fn fadds(d: u32, a: u32, b: u32) -> u32 {
    a_form(59, d, a, b, 0, 21)
}

fn psq_st(s: u32, offset: i32) -> u32 {
    (60 << 26) | (s << 21) | (4 << 16) | (offset as u32 & 0xfff)
}

fn ps_merge11(d: u32, a: u32, b: u32) -> u32 {
    a_form(4, d, a, b, 0, 624)
}

fn mtfsb(bit: u32, set: bool) -> u32 {
    (63 << 26) | (bit << 21) | (if set { 38 } else { 70 } << 1)
}

/// A small assembler with labels for forward and backward branches.
#[derive(Default)]
struct Asm {
    native_play: bool,
    code: Vec<u32>,
    labels: BTreeMap<&'static str, usize>,
    fixups: Vec<(usize, &'static str, u32)>,
}

impl Asm {
    fn push(&mut self, words: impl IntoIterator<Item = u32>) {
        self.code.extend(words);
    }

    fn label(&mut self, name: &'static str) {
        assert!(
            self.labels.insert(name, self.code.len()).is_none(),
            "{name}"
        );
    }

    /// `base` is a branch with a zero displacement: `b`, `bl` or a `bc` form.
    fn branch(&mut self, base: u32, target: &'static str) {
        self.fixups.push((self.code.len(), target, base));
        self.code.push(base);
    }

    fn call(&mut self, target: &'static str) {
        self.branch(0x4800_0001, target);
    }

    fn address(&self, label: &str) -> u32 {
        common::ENTRY + 4 * self.labels[label] as u32
    }

    fn finish(mut self) -> Vec<u32> {
        for (at, target, base) in std::mem::take(&mut self.fixups) {
            let delta = (self.labels[target] as i32 - at as i32) * 4;
            let mask = if base >> 26 == 18 {
                0x03ff_fffc
            } else {
                0xfffc
            };
            self.code[at] = base | (delta as u32 & mask);
        }
        self.code
    }

    /// Compare the word at `offset` from r4 with `expected`; park here if they differ.
    fn expect(&mut self, offset: i32, expected: u32) {
        load_word(&mut self.code, 11, expected);
        self.push([d(32, 10, 4, offset), x(0, 10, 11, 0, false), 0x4082_0000]);
    }

    /// As `expect` for a word holding a signalling NaN's quiet bit (`quiet`: 0x0008_0000 in
    /// a double's high word). Under `quiet-nan-widen` only that bit is ignored.
    fn expect_nan(&mut self, offset: i32, expected: u32, quiet: u32) {
        if !self.native_play {
            self.expect(offset, expected);
            return;
        }
        // rlwinm r10,r10,0,bit + 1,bit - 1: clear the quiet bit
        let bit = quiet.leading_zeros();
        load_word(&mut self.code, 11, expected & !quiet);
        self.push([
            d(32, 10, 4, offset),
            (21 << 26) | (10 << 21) | (10 << 16) | ((bit + 1) << 6) | ((bit - 1) << 1),
            x(0, 10, 11, 0, false),
            0x4082_0000,
        ]);
    }

    /// Compare the words at two offsets from r4; park here if they differ.
    fn expect_same(&mut self, offset: i32, other: i32) {
        self.push([
            d(32, 10, 4, offset),
            d(32, 11, 4, other),
            x(0, 10, 11, 0, false),
            0x4082_0000,
        ]);
    }

    /// Make an FPR's region local a wide one, so arithmetic on it needs a proof.
    fn widen(&mut self, registers: &[u32]) {
        for &r in registers {
            self.push([d(54, r, 4, D_SCRATCH)]);
        }
    }
}

const BEQ: u32 = 0x4182_0000;
const BDNZ: u32 = 0x4200_0000;
const BLR: u32 = 0x4e80_0020;

fn data() -> Vec<u8> {
    let mut data = vec![0u8; 1024];
    let mut put = |offset: i32, bytes: &[u8]| {
        data[offset as usize..offset as usize + bytes.len()].copy_from_slice(bytes)
    };
    put(D_W, &W.to_be_bytes());
    put(D_S, &S.to_be_bytes());
    put(D_ONE, &ONE.to_be_bytes());
    put(D_NAN, &0x7fc0_0000u32.to_be_bytes());
    put(D_QNAN, &0x7ff8_0000_0000_0001u64.to_be_bytes());
    put(D_SNAN, &0x7f80_0001u32.to_be_bytes());
    put(D_SUB1, &1u32.to_be_bytes());
    put(D_SUB3, &3u32.to_be_bytes());
    put(D_HALF, &0.5f32.to_bits().to_be_bytes());
    put(D_A, &0x3f80_0001u32.to_be_bytes());
    put(D_C, &0x3f7f_fffeu32.to_be_bytes());
    put(D_B, &0x437f_0003u32.to_be_bytes());
    put(D_NEG_B, &0xc37f_0003u32.to_be_bytes());
    put(D_FOUR, &4.0f32.to_bits().to_be_bytes());
    put(D_STUB, &(DATA + STUB as u32).to_be_bytes());
    // Undiscovered code: set f1 = W, then continue at the region's interior block.
    let stub = [
        d(50, 1, 4, D_W),
        d(32, 5, 4, D_RESUME),
        mtspr(5, 9),
        0x4e80_0420,
    ];
    for (index, word) in stub.into_iter().enumerate() {
        put((STUB + 4 * index) as i32, &word.to_be_bytes());
    }
    data
}

/// The decrementer handler: enable FP, set f1 = W through the real-mode data address,
/// signal r21 and return with `rfi`.
const HANDLER: [u32; 6] = [
    0x7e80_00a6,                                   // mfmsr r20
    (24 << 26) | (20 << 21) | (20 << 16) | 0x2000, // ori r20,r20,MSR[FP]
    0x7e80_0124,                                   // mtmsr r20
    (50 << 26) | (1 << 21) | (DATA & 0xffff),      // lfd f1,0x4000(0)
    (14 << 26) | (21 << 21) | 1,                   // li r21,1
    0x4c00_0064,                                   // rfi
];

fn program(data: &mut [u8], native_play: bool) -> Vec<u32> {
    let mut asm = Asm {
        native_play,
        ..Default::default()
    };
    load_word(&mut asm.code, 4, DATA);
    load_word(&mut asm.code, 5, alchemii_ppc::HID2_PSE);
    asm.push([mtspr(5, 920), d(14, 5, 0, 0), mtspr(5, 912)]); // PSE on, GQR0 float
    load_word(&mut asm.code, 3, 0x8000_0900);
    for (index, word) in HANDLER.into_iter().enumerate() {
        load_word(&mut asm.code, 5, word);
        asm.push([d(36, 5, 3, 4 * index as i32)]);
    }
    load_word(&mut asm.code, 5, 0x7fff_ffff);
    asm.push([mtspr(5, 22)]); // postpone the decrementer, then enable FP and EE
    asm.push([0x7c00_00a6, d(24, 0, 0, 0xa000), 0x7c00_0124]);
    asm.call("main");
    asm.push([d(14, 1, 0, 42), 0x4800_0000]);

    asm.label("main");
    asm.push([0x7fe8_02a6]); // mflr r31
    for (case, r7, r6) in [
        ("back_edge", 0, 128),
        ("join", 0, 136),
        ("join", 1, 140),
        ("indirect", 0, 148),
        ("undiscovered", 1, 152),
        ("interior_wide", 0, 156),
        ("interior_single", 0, 160),
        ("interior_owner", 0, 164),
        ("suppressed", 0, 168),
        ("select", 0, 172),
        ("sum_lane", 0, 180),
        ("nan_bits", 0, 192),
        ("subnormal", 0, 208),
        ("fused", 0, 256),
        ("proven", 0, 288),
        ("sum_nan", 0, 312),
        ("helper_add", 0, 360),
        ("helper_sum_a", 0, 376),
        ("helper_sum_b", 0, 392),
        ("round_snan", 0, 408),
        ("decrementer", 0, 144),
    ] {
        asm.push([d(14, 7, 0, r7), d(14, 6, 4, r6)]);
        if case == "decrementer" {
            // Arm the decrementer outside the case, so its region starts at the first block.
            asm.push([d(14, 21, 0, 0), d(14, 5, 0, 40), mtspr(5, 22)]);
        }
        asm.call(case);
        if case.starts_with("helper_") {
            // Keep this stfd in the caller so the producer can hold f12 in single precision.
            asm.push([d(54, 12, 6, 8)]);
        }
    }
    asm.push([mtspr(31, 8), BLR]);

    // 1. Back edge: f1 = 1.0, then W before the back edge.
    asm.label("back_edge");
    asm.push([
        d(48, 3, 4, D_S),
        d(48, 1, 4, D_ONE),
        d(14, 5, 0, 2),
        mtspr(5, 9),
    ]);
    asm.widen(&[3]);
    asm.push([d(14, 6, 6, -4)]);
    asm.label("back_edge.loop");
    asm.push([fadds(2, 1, 3), d(53, 2, 6, 4), d(50, 1, 4, D_W)]); // stfsu f2,4(r6)
    asm.branch(BDNZ, "back_edge.loop");
    asm.expect(128, ONE);
    asm.expect(132, SUM_WIDE);
    asm.push([BLR]);

    // 2. Join: f1 = 1.0 from lfs on one path, W from lfd on the other.
    asm.label("join");
    asm.push([d(48, 3, 4, D_S)]);
    asm.widen(&[3]);
    asm.push([d(11, 0, 7, 0)]);
    asm.branch(BEQ, "join.single");
    asm.push([d(50, 1, 4, D_W)]);
    asm.branch(0x4800_0000, "join.add");
    asm.label("join.single");
    asm.push([d(48, 1, 4, D_ONE)]);
    asm.label("join.add");
    asm.push([fadds(2, 1, 3), d(52, 2, 6, 0), BLR]);

    // 3b. An indirect callee sets f1 = W between the load and the add.
    asm.label("indirect");
    asm.push([
        x(12, 8, 0, 339, false),
        d(48, 3, 4, D_S),
        d(48, 1, 4, D_ONE),
    ]);
    asm.widen(&[3]);
    let callee = asm.code.len();
    asm.push([0, 0, mtspr(5, 9), 0x4e80_0421]); // load the callee address, mtctr, bctrl
    asm.push([fadds(2, 1, 3), d(52, 2, 6, 0), mtspr(12, 8)]);
    asm.expect(148, SUM_WIDE);
    asm.push([d(50, 1, 4, D_W), BLR]);
    asm.label("set_wide");
    asm.push([d(50, 1, 4, D_W), BLR]);

    // 3c. Code outside the region's discovered code sets f1 = W, then continues at an
    // interior block that internal edges reach with f1 proven.
    asm.label("undiscovered");
    asm.push([d(48, 3, 4, D_S), d(48, 1, 4, D_ONE), d(32, 5, 4, D_STUB)]);
    asm.widen(&[3]);
    asm.push([d(11, 0, 7, 0)]);
    asm.branch(BEQ, "undiscovered.add");
    asm.push([mtspr(5, 9), 0x4e80_0420]); // bctr into the stub
    asm.label("undiscovered.add");
    asm.push([fadds(2, 1, 3), d(52, 2, 6, 0)]);
    asm.expect(152, SUM_WIDE);
    asm.push([d(50, 1, 4, D_W), BLR]);

    // 4. Another region branches into an interior block whose internal edges prove f1.
    asm.label("interior_wide");
    asm.push([d(14, 7, 0, 1), d(50, 1, 4, D_W)]);
    asm.branch(0x4800_0000, "interior.add");
    asm.label("interior_single");
    asm.push([d(14, 7, 0, 1), d(48, 1, 4, D_ONE)]);
    asm.branch(0x4800_0000, "interior.add");
    asm.label("interior_owner");
    asm.push([d(48, 1, 4, D_ONE), d(11, 0, 7, 0)]);
    asm.branch(BEQ, "interior.add");
    asm.push([0x6000_0000]);
    asm.label("interior.add");
    asm.push([d(48, 3, 4, D_S)]);
    asm.widen(&[3]);
    asm.push([fadds(2, 1, 3), d(52, 2, 6, 0), d(50, 1, 4, D_W), BLR]);

    // 5a. A write suppressed by FPSCR[ZE] leaves the wide f1 in place.
    asm.label("suppressed");
    asm.push([
        d(48, 3, 4, D_S),
        d(50, 1, 4, D_W),
        d(48, 4, 4, D_FOUR),
        d(48, 5, 4, D_ZERO),
    ]);
    asm.widen(&[3, 4, 5]);
    asm.push([
        mtfsb(27, true),
        a_form(59, 1, 4, 5, 0, 18), // fdivs f1,f4,f5
        mtfsb(27, false),
        fadds(2, 1, 3),
        d(52, 2, 6, 0),
    ]);
    asm.push([BLR]);

    // 5b. fsel proves its result only if both selectable sources are proven.
    asm.label("select");
    asm.push([
        d(48, 3, 4, D_S),
        d(48, 9, 4, D_ONE),
        d(50, 1, 4, D_W),
        d(48, 13, 4, D_ONE),
    ]);
    asm.widen(&[3, 9, 13]);
    asm.push([
        a_form(63, 2, 9, 13, 1, 23), // fsel f2,f9,f1,f13: f9 >= 0 selects W
        fadds(2, 2, 3),
        d(52, 2, 6, 0),
        d(48, 9, 4, D_NAN),
        d(48, 1, 4, D_ONE),
        d(50, 13, 4, D_W),
        a_form(63, 2, 9, 13, 1, 23), // a NaN f9 selects W from f13
        fadds(2, 2, 3),
        d(52, 2, 6, 4),
        BLR,
    ]);

    // 5c. The copied lane of ps_sum0 keeps operand C's lane 1, and that of ps_sum1 keeps
    // C's lane 0, here W in both.
    asm.label("sum_lane");
    asm.push([
        d(50, 1, 4, D_W),
        a_form(4, 1, 1, 1, 0, 528), // ps_merge00 f1,f1,f1
        d(48, 10, 4, D_ONE),
        d(48, 11, 4, D_ONE),
        a_form(4, 2, 10, 11, 1, 10), // ps_sum0 f2,f10,f1,f11
        a_form(4, 3, 10, 11, 1, 11), // ps_sum1 f3,f10,f1,f11
        d(48, 12, 4, D_S),
    ]);
    asm.widen(&[10, 11, 12]);
    asm.push([
        a_form(4, 5, 2, 12, 0, 21), // ps_add f5,f2,f12
        psq_st(5, 180),
        a_form(4, 6, 3, 12, 0, 21), // ps_add f6,f3,f12
        psq_st(6, 304),
        BLR,
    ]);

    // 5d. NaN payloads: frsp of a wide quiet NaN under round toward zero, and a single
    // signalling NaN held through fmr.
    asm.label("nan_bits");
    asm.push([
        mtfsb(31, true),
        d(50, 1, 4, D_QNAN),
        a_form(63, 2, 0, 1, 0, 12), // frsp f2,f1
        a_form(63, 5, 0, 2, 0, 72), // fmr f5,f2
        d(54, 5, 6, 0),
        mtfsb(31, false),
        d(48, 6, 4, D_SNAN),
        a_form(63, 7, 0, 6, 0, 72), // fmr f7,f6
        d(54, 7, 6, 8),
        BLR,
    ]);

    // 5e. The lane ps_sum0/ps_sum1 copy from a wide-held C keeps its exact bits: a proven
    // signalling NaN from lfs, and the NaN a ps_add helper propagates from a wide quiet NaN
    // with a payload below the single fraction. ps_sum1 writes over C itself.
    asm.label("sum_nan");
    asm.push([
        d(48, 16, 4, D_ONE),
        d(48, 17, 4, D_ONE),
        d(48, 18, 4, D_SNAN),
        a_form(4, 2, 16, 17, 18, 10), // ps_sum0 f2,f16,f18,f17
        ps_merge11(3, 2, 2),
        d(54, 3, 4, 312),              // stfd: the copied lane 1
        a_form(4, 18, 16, 17, 18, 11), // ps_sum1 f18,f16,f18,f17
        d(54, 18, 4, 320),             // stfd: the copied lane 0; f18 is held wide
        d(50, 20, 4, D_QNAN),
        a_form(4, 20, 20, 20, 0, 528), // ps_merge00 f20,f20,f20
        a_form(4, 12, 20, 16, 0, 21),  // ps_add f12,f20,f16
        d(54, 12, 4, 328),
        ps_merge11(13, 12, 12),
        d(54, 13, 4, 336),
        a_form(4, 14, 16, 17, 12, 10), // ps_sum0 f14,f16,f12,f17
        ps_merge11(15, 14, 14),
        d(54, 15, 4, 344),
        a_form(4, 12, 16, 17, 12, 11), // ps_sum1 f12,f16,f12,f17
        d(54, 12, 4, 352),
        BLR,
    ]);

    // 5f. A helper can propagate a wide NaN into f12. Its local value copied by ps_sum1
    // must agree with the value visible to the caller, whatever payload Play chooses.
    for (label, producer) in [
        ("helper_add", a_form(4, 12, 20, 16, 0, 21)), // ps_add f12,f20,f16
        ("helper_sum_a", a_form(4, 12, 20, 17, 16, 10)), // ps_sum0 f12,f20,f16,f17
        ("helper_sum_b", a_form(4, 12, 16, 20, 17, 10)), // ps_sum0 f12,f16,f17,f20
    ] {
        asm.label(label);
        asm.push([
            d(48, 16, 4, D_ONE),
            d(48, 17, 4, D_ONE),
            d(50, 20, 4, D_QNAN),
            a_form(4, 20, 20, 20, 0, 528), // ps_merge00 f20,f20,f20
            producer,
            a_form(4, 14, 16, 17, 12, 11), // ps_sum1 f14,f16,f12,f17
            d(54, 14, 6, 0),
            BLR,
        ]);
    }

    // 5g. frsp is arithmetic even when its input already fits a single. Its result
    // must be quiet, but reading the source again must still give the original bits.
    asm.label("round_snan");
    asm.push([
        d(48, 1, 4, D_SNAN),
        a_form(63, 2, 0, 1, 0, 12), // frsp f2,f1
        d(52, 2, 6, 0),
        d(52, 1, 6, 4),
        d(32, 10, 6, 0),
        // rlwinm r10,r10,0,1,9: check only the exponent and quiet bit of the result.
        (21 << 26) | (10 << 21) | (10 << 16) | (1 << 6) | (9 << 1),
        d(36, 10, 6, 0),
        BLR,
    ]);

    // 6. Binary32 arithmetic keeps subnormal operands and results, under NI = 0 and 1.
    // The second half takes its operands across an internal edge.
    asm.label("subnormal");
    asm.push([
        d(48, 1, 4, D_SUB1),
        d(48, 2, 4, D_SUB3),
        d(48, 6, 4, D_HALF),
    ]);
    asm.widen(&[1, 2, 6]);
    for (ni, base, label) in [(false, 0, "subnormal.ni0"), (true, 24, "subnormal.ni1")] {
        asm.push([mtfsb(29, ni), d(11, 0, 7, 0)]);
        asm.branch(BEQ, label);
        asm.label(label);
        asm.push([
            fadds(7, 1, 1),
            d(52, 7, 6, base),
            a_form(59, 8, 2, 0, 6, 25), // fmuls f8,f2,f6
            d(52, 8, 6, base + 4),
            a_form(4, 9, 1, 1, 0, 21), // ps_add f9,f1,f1
            psq_st(9, 208 + base + 8),
            a_form(4, 10, 2, 0, 6, 25), // ps_mul f10,f2,f6
            psq_st(10, 208 + base + 16),
        ]);
    }
    asm.push([mtfsb(29, false), BLR]);

    // 7. Fused operations round once, natively and on WebAssembly.
    asm.label("fused");
    asm.push([
        d(48, 1, 4, D_A),
        d(48, 2, 4, D_C),
        d(48, 3, 4, D_B),
        d(48, 4, 4, D_NEG_B),
    ]);
    asm.widen(&[1, 2, 3, 4]);
    asm.push([d(11, 0, 7, 0)]);
    asm.branch(BEQ, "fused.ops");
    asm.label("fused.ops");
    asm.push([
        a_form(59, 5, 1, 3, 2, 29), // fmadds f5,f1,f2,f3
        d(52, 5, 6, 0),
        a_form(4, 6, 1, 3, 2, 29), // ps_madd f6,f1,f2,f3
        psq_st(6, 260),
        a_form(59, 7, 1, 3, 2, 31), // fnmadds f7,f1,f2,f3
        d(52, 7, 6, 12),
        a_form(59, 8, 1, 4, 2, 28), // fmsubs f8,f1,f2,f4
        d(52, 8, 6, 16),
        BLR,
    ]);

    // Proofs that do hold: a join where both paths load singles, and a loop that keeps
    // f1 across its back edge.
    asm.label("proven");
    asm.push([d(48, 3, 4, D_S), d(48, 1, 4, D_ONE), d(11, 0, 7, 0)]);
    asm.widen(&[3]);
    asm.branch(BEQ, "proven.join");
    asm.push([d(48, 1, 4, D_ONE)]);
    asm.label("proven.join");
    asm.push([fadds(2, 1, 3), d(52, 2, 6, 0), d(14, 5, 0, 3), mtspr(5, 9)]);
    asm.label("proven.loop");
    asm.push([fadds(2, 1, 3), d(53, 2, 6, 4)]);
    asm.branch(BDNZ, "proven.loop");
    asm.push([d(50, 1, 4, D_W), BLR]);

    // 3a. A decrementer interrupt at the loop's service point sets f1 = W.
    asm.label("decrementer");
    asm.push([d(48, 3, 4, D_S), d(48, 1, 4, D_ONE)]);
    asm.widen(&[3]);
    asm.label("decrementer.wait");
    asm.push([d(14, 22, 22, 1), d(11, 0, 21, 0)]);
    asm.branch(BEQ, "decrementer.wait");
    asm.push([fadds(2, 1, 3), d(52, 2, 6, 0), d(50, 1, 4, D_W)]);
    for (offset, word) in [
        (128, ONE),
        (132, SUM_WIDE),
        (136, ONE),
        (140, SUM_WIDE),
        (144, SUM_WIDE),
        (148, SUM_WIDE),
        (152, SUM_WIDE),
        (156, SUM_WIDE),
        (160, ONE),
        (164, ONE),
        (168, SUM_WIDE),
        (172, SUM_WIDE),
        (176, SUM_WIDE),
        (184, SUM_WIDE),
        (192, 0x7ff8_0000),
        (196, 1),
        (204, 0x2000_0000),
        (288, ONE),
        (292, ONE),
        (296, ONE),
        (300, ONE),
        (304, SUM_WIDE),
        (316, 0x2000_0000),
        (324, 0x2000_0000),
        (408, 0x7fc0_0000),
    ] {
        asm.expect(offset, word);
    }
    // The signalling NaN 0x7FF0000020000000 held through fmr, then copied by ps_sum0/1.
    for offset in [200, 312, 320] {
        asm.expect_nan(offset, 0x7ff0_0000, 0x0008_0000);
    }
    asm.expect_nan(412, 0x7f80_0001, 0x0040_0000);
    // The copied lanes equal C's lanes 1 and 0, whatever NaN the ps_add wrote.
    for (copy, lane) in [(344, 336), (352, 328)] {
        asm.expect_same(copy, lane);
        asm.expect_same(copy + 4, lane + 4);
    }
    for base in [360, 376, 392] {
        asm.expect_same(base, base + 8);
        asm.expect_same(base + 4, base + 12);
    }
    for base in [208, 232] {
        for offset in (0..24).step_by(4) {
            asm.expect(base + offset, 2);
        }
    }
    for (offset, word) in [
        (256, 0x4380_0001),
        (260, 0x4380_0001),
        (264, 0x4380_0001),
        (268, 0xc380_0001),
        (272, 0x4380_0001),
    ] {
        asm.expect(offset, word);
    }
    asm.push([BLR]);

    let callee_address = asm.address("set_wide");
    let resume = asm.address("undiscovered.add");
    data[D_RESUME as usize..D_RESUME as usize + 4].copy_from_slice(&resume.to_be_bytes());
    let mut code = asm.finish();
    code[callee] = d(15, 5, 0, (callee_address >> 16) as i32);
    code[callee + 1] = d(24, 5, 5, (callee_address & 0xffff) as i32);
    code
}

fn build(root: &Path, disc: &Path, out: &Path, args: &[&str]) {
    let built = common::alchemii()
        .arg("build")
        .arg(disc)
        .arg("--out")
        .arg(out)
        .arg("--storage")
        .arg(root.join("library"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&built.stderr)
    );
}

/// Run a native build until it parks and return its report.
fn run_native(dir: &Path, disc: &Path) -> serde_json::Value {
    let report = dir.join("report.json");
    let run = Command::new(dir.join("alchemii-game"))
        .current_dir(dir)
        .arg(disc)
        .args(["--headless", "--max-cycles", "400000", "--report"])
        .arg(&report)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    serde_json::from_slice(&fs::read(report).unwrap()).unwrap()
}

/// Run a web build under node until it parks and return its report.
fn run_web(dir: &Path, disc: &Path, prefix: &Path) -> serde_json::Value {
    let run = Command::new("node")
        .arg(dir.join("node-check.mjs"))
        .arg(disc)
        .arg(prefix)
        .args(["--cycles", "400000"])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let mut report = prefix.as_os_str().to_owned();
    report.push("-report.json");
    serde_json::from_slice(&fs::read(report).unwrap()).unwrap()
}

#[test]
fn proven_singles_match_the_default_build_on_native_and_wasm_v2() {
    let temp = Scratch::new();
    let root = temp.path();
    let fixture = |native_play| {
        let mut data = data();
        let code = program(&mut data, native_play);
        let path = root.join(if native_play {
            "native-play.iso"
        } else {
            "singles.iso"
        });
        fs::write(
            &path,
            fixture_with_data_address(root, &code, &data, DATA).iso,
        )
        .unwrap();
        path
    };
    let strict = fixture(false);
    let relaxed = fixture(true);
    let native = root.join("native");
    let web = root.join("web");
    for (name, play, tiers) in common::NAMED_PLAY_BUILDS {
        let mut args = Vec::new();
        if play {
            args.push("--play");
            args.extend(
                tiers
                    .map(|policy| ["--play-tiers", policy])
                    .into_iter()
                    .flatten(),
            );
        }
        let disc = if play { &relaxed } else { &strict };
        build(root, disc, &native, &args);
        let dir = if play {
            native.join("play-v2")
        } else {
            native.clone()
        };
        let report = run_native(&dir, disc);
        assert_eq!(report["sp"], 42, "native {name} parked at {}", report["pc"]);

        if play {
            args.extend(["--target", "web"]);
            build(root, &strict, &web, &args);
            let report = run_web(&web.join("play-v2"), &strict, &root.join(name));
            assert_eq!(report["sp"], 42, "Wasm {name} parked at {}", report["pc"]);
        }
    }
}
