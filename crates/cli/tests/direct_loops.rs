#![cfg_attr(test, allow(clippy::unwrap_used))]

//! Direct WebAssembly Play regions keep guest registers in Wasm locals across blocks and loop
//! iterations (spec 05 §10.3). These loops leave that code in every way there is: an early
//! exit, a data fault, a decrementer interrupt at a poll point, a call, a floating-point
//! helper and a service check that resumes the loop. Each time, guest code records every
//! register. The reference evaluator runs the same program first, and the build must record
//! the same words.

#[allow(dead_code)]
mod common;

use common::{
    ENTRY, NAMED_PLAY_BUILDS, Scratch, d, fixture_with_data_address, load_word, mtspr, x,
};
use alchemii_disc::Disc;
use alchemii_runtime::{Config, HardwareConfig, Host, Profile, desktop};
use std::{collections::BTreeMap, fs, path::Path, process::Command};

const DATA: u32 = 0x8004_0000;
/// Word offsets into the data section.
const EXPECTED_WORDS: i32 = 0;
const SEEDS: i32 = 16;
const FLOATS: i32 = 160;
const POINTERS: i32 = 256;
const GOOD: i32 = 384;
const WIDE: i32 = 448;
const DEVICES: i32 = 456;
const NAN: i32 = 460;
const LOCKED: i32 = 464;
const SIGNALLING: i32 = 472;
const TINY: i32 = 480;
const SCRATCH: i32 = 512;
const EXPECTED: usize = 1024;

/// The log of register records, in physical memory. r2 points at the next record, so the
/// exception handler can use it with translation off.
const LOG: u32 = 0x0010_0000;
const RECORD: i32 = 288;
const HANDLER: u32 = 0x8000_2000;

const BLR: u32 = 0x4e80_0020;
const BCTRL: u32 = 0x4e80_0421;
const B: u32 = 0x4800_0000;
const BL: u32 = 0x4800_0001;
const BDNZ: u32 = 0x4200_0000;
const BEQ: u32 = 0x4182_0000;
const BNE: u32 = 0x4082_0000;
const BGT: u32 = 0x4181_0000;
/// Decrement CTR, then branch if it is not zero and cr0 is not equal.
const BDNZF_EQ: u32 = 0x4002_0000;

const XER: u32 = 1;
const LR: u32 = 8;
const CTR: u32 = 9;
const DSISR: u32 = 18;
const DAR: u32 = 19;
const DEC: u32 = 22;
const SRR0: u32 = 26;
const SRR1: u32 = 27;
/// SPRG1 to SPRG3 hold the pointer a fault is retried with, the decrementer interval and how
/// many interrupts are left.
const RETRY: u32 = 273;
const INTERVAL: u32 = 274;
const COUNT: u32 = 275;
/// The interrupts each timed loop takes. A loop polls at its back edge only when an iteration
/// ends exactly on the deadline, so the intervals have to drift through every alignment.
const INTERRUPTS: i32 = 72;
const NEVER: u32 = 0x7fff_ffff;

fn mfspr(register: u32, spr: u32) -> u32 {
    x(register, spr & 31, spr >> 5, 339, false)
}

fn li(register: u32, value: i32) -> u32 {
    d(14, register, 0, value)
}

fn addi(to: u32, from: u32, value: i32) -> u32 {
    d(14, to, from, value)
}

fn add(to: u32, a: u32, b: u32) -> u32 {
    x(to, a, b, 266, false)
}

fn xor(to: u32, a: u32, b: u32) -> u32 {
    x(a, to, b, 316, false)
}

fn fp(op: u32, to: u32, a: u32, b: u32, c: u32, xo: u32) -> u32 {
    op << 26 | to << 21 | a << 16 | b << 11 | c << 6 | xo << 1
}

/// `psq_l` (56) or `psq_st` (60) through GQR0, which holds the float format.
fn psq(op: u32, register: u32, base: u32, offset: i32) -> u32 {
    op << 26 | register << 21 | base << 16 | (offset as u32 & 0xfff)
}

#[derive(Default)]
struct Asm {
    code: Vec<u32>,
    labels: BTreeMap<String, usize>,
    fixups: Vec<(usize, String, u32)>,
}

impl Asm {
    fn push(&mut self, words: impl IntoIterator<Item = u32>) {
        self.code.extend(words);
    }

    fn label(&mut self, name: impl Into<String>) {
        let name = name.into();
        assert!(
            self.labels.insert(name.clone(), self.code.len()).is_none(),
            "{name}"
        );
    }

    fn branch(&mut self, base: u32, target: impl Into<String>) {
        self.fixups.push((self.code.len(), target.into(), base));
        self.code.push(base);
    }

    /// Load the address of `label` with the fixed pair `lis`, `ori`.
    fn address(&mut self, register: u32, label: impl Into<String>) {
        self.fixups.push((self.code.len(), label.into(), 0));
        self.push([d(15, register, 0, 0), d(24, register, register, 0)]);
    }

    fn finish(mut self) -> Vec<u32> {
        for (at, target, base) in std::mem::take(&mut self.fixups) {
            let to = self.labels[&target];
            if base == 0 {
                let address = ENTRY + 4 * to as u32;
                self.code[at] |= address >> 16;
                self.code[at + 1] |= address & 0xffff;
                continue;
            }
            let delta = (to as i32 - at as i32) * 4;
            let mask = if base >> 26 == 18 {
                0x03ff_fffc
            } else {
                0xfffc
            };
            self.code[at] = base | delta as u32 & mask;
        }
        self.code
    }
}

/// Store f0 to f7 as two doubles each, through scratch f31.
fn record_floats(base: u32) -> impl Iterator<Item = u32> {
    (0..8u32).flat_map(move |r| {
        [
            d(54, r, base, 152 + 8 * r as i32),
            fp(4, 31, r, r, 0, 624), // ps_merge11 f31,fr,fr
            d(54, 31, base, 216 + 8 * r as i32),
        ]
    })
}

/// Record every register with the machine state a fault or interrupt delivers, repair a
/// faulting pointer in r10 or set the next decrementer value, and go back.
fn handler() -> Vec<u32> {
    let mut code = vec![d(36, 0, 2, 116), d(36, 3, 2, 120)];
    for (spr, at) in [
        (SRR0, 124),
        (SRR1, 128),
        (XER, 136),
        (LR, 140),
        (CTR, 144),
        (DAR, 280),
        (DSISR, 284),
    ] {
        code.extend([mfspr(4, spr), d(36, 4, 2, at)]);
    }
    code.extend([
        x(4, 0, 0, 19, false), // mfcr r4
        d(36, 4, 2, 132),
        d(36, 1, 2, 148),
        x(5, 0, 0, 83, false), // mfmsr r5
        d(24, 5, 5, 0x2000),
        x(5, 0, 0, 146, false), // mtmsr r5, with FP
    ]);
    code.extend(record_floats(2));
    code.extend([
        d(11, 0, 3, 0x900), // cmpwi r3,0x900
        BEQ | 16,
        mfspr(5, RETRY),
        d(36, 5, 2, 28), // the saved r10
        B | 60,
        // Leave a value in f1 that no single can hold.
        d(15, 5, 0, (DATA as i32 & 0x0fff_ffff) >> 16),
        d(50, 1, 5, WIDE),
        // Each interval is longer than the last, until the count runs out.
        mfspr(5, INTERVAL),
        addi(5, 5, 1),
        mtspr(5, INTERVAL),
        mfspr(6, COUNT),
        addi(6, 6, -1),
        mtspr(6, COUNT),
        d(11, 0, 6, 0), // cmpwi r6,0
        BGT | 12,
        d(15, 5, 0, 0x7fff),
        x(0, 0, 0, 598, false), // sync
        mtspr(5, DEC),
        x(0, 0, 0, 598, false),              // sync
        x(4, 0, 0, 144, false) | 0xff << 12, // mtcrf 255,r4
        d(46, 3, 2, 0),                      // lmw r3,0(r2)
        addi(2, 2, RECORD),
        0x4c00_0064, // rfi
    ]);
    code
}

/// The ways a case arms the decrementer.
#[derive(Clone, Copy)]
enum Timer {
    Off,
    /// `INTERRUPTS` interrupts, the first after this many ticks.
    At(i32),
}

/// Emit `body` as function `name`. A `big` one also has cold blocks that take it past
/// the size up to which a region holds its registers throughout.
fn function(asm: &mut Asm, name: &str, big: bool, body: &dyn Fn(&mut Asm, &str)) {
    asm.label(name);
    if big {
        asm.push([d(11, 7 << 2, 4, 0)]); // cmpwi cr7,r4,0
        asm.branch(BEQ | 28 << 16, format!("{name}.pad"));
        asm.label(format!("{name}.start"));
    }
    body(asm, name);
    if big {
        asm.label(format!("{name}.pad"));
        for block in 0..12 {
            asm.push(std::iter::repeat_n(addi(12, 12, 1), 4));
            asm.branch(BEQ | 28 << 16, format!("{name}.pad{block}"));
            asm.label(format!("{name}.pad{block}"));
        }
        asm.branch(B, format!("{name}.start"));
    }
}

type Body = fn(&mut Asm, &str);

/// The loops. Each starts from the seeded registers, with r4 = `DATA`.
const CASES: &[(&str, Timer, Body)] = &[
    // An early exit in the middle of an iteration, with writes before and after it.
    ("early_exit", Timer::Off, |asm, name| {
        asm.push([li(9, 60), mtspr(9, CTR), li(5, 0), li(6, 900), li(7, 9000)]);
        asm.label(format!("{name}.loop"));
        asm.push([add(5, 5, 6), addi(6, 6, -3), x(0, 5, 7, 0, false)]);
        asm.branch(BGT, format!("{name}.out"));
        asm.push([xor(8, 8, 5), d(13, 11, 8, -1)]); // addic. r11
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.label(format!("{name}.out"));
        asm.push([BLR]);
    }),
    // The exit transfers to another function, which then returns to the caller.
    ("early_tail", Timer::Off, |asm, name| {
        asm.push([li(9, 60), mtspr(9, CTR), li(5, 0), li(6, 900), li(7, 9000)]);
        asm.label(format!("{name}.loop"));
        asm.push([add(5, 5, 6), addi(6, 6, -3), x(0, 5, 7, 0, false)]);
        asm.branch(BGT, "stir");
        asm.push([xor(8, 8, 5)]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // A one-block loop that ends on CR before CTR runs out.
    ("compound_exit", Timer::Off, |asm, name| {
        asm.push([li(9, 500), mtspr(9, CTR), li(5, 0)]);
        asm.label(format!("{name}.loop"));
        asm.push([addi(5, 5, 7), xor(8, 8, 5), add(6, 6, 8), d(11, 0, 5, 700)]);
        asm.branch(BDNZF_EQ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // The carry and a register only one path writes live across iterations.
    ("carry", Timer::Off, |asm, name| {
        asm.push([li(9, 40), mtspr(9, CTR), addi(14, 4, SEEDS - 4)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            d(33, 10, 14, 4),        // lwzu r10,4(r14)
            x(5, 5, 10, 138, false), // adde r5,r5,r10
            d(28, 5, 11, 1),         // andi. r11,r5,1
        ]);
        asm.branch(BEQ, format!("{name}.even"));
        asm.push([addi(7, 7, 5), x(6, 6, 5, 10, false)]); // addc r6,r6,r5
        asm.label(format!("{name}.even"));
        asm.push([d(11, 1 << 2, 9, 3), addi(9, 9, -1)]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // Every pointer but one is good. The bad one faults with the iteration half done.
    ("fault_load", Timer::Off, |asm, name| {
        asm.push([li(9, 12), mtspr(9, CTR), addi(14, 4, POINTERS - 4)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            d(33, 10, 14, 4),
            addi(5, 5, 7),
            xor(8, 8, 5),
            d(32, 11, 10, 0),
            add(6, 6, 11),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    ("fault_store", Timer::Off, |asm, name| {
        asm.push([li(9, 12), mtspr(9, CTR), addi(14, 4, POINTERS - 4)]);
        asm.label(format!("{name}.loop"));
        asm.push([d(33, 10, 14, 4), addi(5, 5, 7), d(28, 5, 11, 2)]);
        asm.branch(BEQ, format!("{name}.skip"));
        asm.push([xor(8, 8, 5), addi(7, 7, 1)]);
        asm.label(format!("{name}.skip"));
        asm.push([
            fp(59, 1, 1, 2, 0, 21), // fadds f1,f1,f2
            d(36, 5, 10, 16),
            d(52, 1, 10, 20),
            add(6, 6, 5),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // A paired load faults while other pairs and a half-written register are pending.
    ("fault_pair", Timer::Off, |asm, name| {
        asm.push([li(9, 12), mtspr(9, CTR), addi(14, 4, POINTERS - 4)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            d(33, 10, 14, 4),
            d(50, 3, 4, FLOATS),   // lfd f3 keeps its second half
            fp(4, 2, 2, 5, 0, 21), // ps_add f2,f2,f5
            addi(5, 5, 1),
            psq(56, 1, 10, 0),
            fp(4, 4, 1, 4, 5, 29), // ps_madd f4,f1,f5,f4
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // Neighbouring accesses that full code checks once, with a fault in the middle of them.
    ("fault_span", Timer::Off, |asm, name| {
        asm.push([li(9, 12), mtspr(9, CTR), addi(14, 4, POINTERS - 4)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            d(33, 10, 14, 4),
            addi(5, 5, 7),
            fp(59, 3, 3, 2, 0, 21), // fadds f3,f3,f2
            d(48, 1, 10, 4),
            d(32, 11, 10, 0),
            d(40, 12, 10, 2), // lhz r12
            addi(7, 7, 3),
            d(36, 5, 10, 16),
            d(52, 3, 10, 20),
            d(50, 6, 10, 8), // lfd f6
            d(54, 1, 10, 24),
            add(6, 6, 11),
            add(6, 6, 12),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // One check for everything a block reaches from a register, through additions, copies and
    // updates, with other instructions between the accesses. One pointer faults in the middle.
    ("fault_shared", Timer::Off, |asm, name| {
        asm.push([
            li(9, 12),
            mtspr(9, CTR),
            addi(14, 4, POINTERS - 4),
            addi(15, 4, SCRATCH),
        ]);
        asm.label(format!("{name}.loop"));
        asm.push([
            d(33, 10, 14, 4),
            addi(12, 15, 8),
            d(36, 5, 12, 4),
            fp(59, 3, 3, 2, 0, 21), // fadds f3,f3,f2
            d(52, 3, 12, 8),
            addi(5, 5, 7),
            d(32, 11, 10, 0),
            fp(63, 1 << 2, 3, 2, 0, 0), // fcmpu cr1,f3,f2
            d(40, 7, 10, 6),            // lhz r7
            d(37, 11, 15, 16),          // stwu r11
            x(15, 13, 15, 444, false),  // mr r13,r15
            fp(59, 4, 3, 0, 2, 25),     // fmuls f4,f3,f2
            d(54, 4, 13, 8),            // stfd f4
            d(48, 1, 10, 4),
            psq(60, 1, 13, 16),
            xor(8, 8, 7),
            d(32, 6, 15, 8),
            psq(56, 5, 15, 12),
            d(42, 12, 13, 0), // lha r12
            d(34, 13, 13, 3), // lbz r13
            d(50, 6, 15, 8),  // lfd f6
            add(6, 6, 12),
            addi(15, 15, -16),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // A device access between accesses to RAM that were checked before it.
    ("device_shared", Timer::Off, |asm, name| {
        asm.push([
            li(9, 9),
            mtspr(9, CTR),
            d(32, 10, 4, DEVICES),
            d(32, 11, 4, LOCKED),
        ]);
        asm.label(format!("{name}.loop"));
        asm.push([
            addi(5, 5, 7),
            d(36, 5, 4, SCRATCH),
            fp(59, 3, 3, 2, 0, 21), // fadds f3,f3,f2
            d(52, 3, 4, SCRATCH + 4),
            xor(7, 7, 5),
            d(32, 12, 10, 0x3004), // interrupt mask
            fp(59, 4, 4, 2, 0, 21),
            d(36, 12, 10, 0x3004),
            d(48, 1, 4, SCRATCH + 4),
            d(36, 7, 11, 0),
            fp(59, 5, 1, 2, 0, 21),
            d(52, 5, 11, 4),
            d(32, 6, 4, SCRATCH),
            psq(60, 5, 4, SCRATCH + 8),
            fp(59, 6, 5, 2, 0, 21),
            d(32, 8, 11, 0),
            d(48, 7, 11, 4),
            psq(56, 2, 4, SCRATCH + 8),
            add(8, 8, 6),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // A loop of many blocks, as in a square root taken bit by bit: most condition results
    // are never read, and the last one is made only on the way out.
    ("many_blocks", Timer::Off, |asm, name| {
        asm.push([li(9, 1 << 14), li(11, 0), li(12, 0), addi(16, 5, 9)]);
        asm.label(format!("{name}.loop"));
        asm.push([add(10, 11, 9), x(0, 10, 16, 0, false), addi(17, 10, 0)]);
        asm.branch(BGT, format!("{name}.zero"));
        asm.push([d(11, 2 << 2, 12, 40)]); // cmpwi cr2,r12,40
        asm.branch(BEQ, format!("{name}.same"));
        asm.push([add(11, 10, 9), xor(16, 16, 10)]);
        asm.label(format!("{name}.same"));
        asm.push([d(28, 16, 13, 3)]); // andi. r13
        asm.branch(BNE, format!("{name}.zero"));
        asm.push([addi(12, 12, 1)]);
        asm.label(format!("{name}.zero"));
        asm.push([x(16, 13, 16, 266, false)]); // add r16,r13,r16
        for part in 0..4 {
            asm.push([d(28, 16, 13, 1 << part)]);
            asm.branch(BEQ, format!("{name}.part{part}"));
            asm.push([addi(6, 6, 1 + part)]);
            asm.label(format!("{name}.part{part}"));
        }
        asm.push([
            0x5529_f87e, // srwi r9,r9,1
            d(11, 0, 9, 0),
        ]);
        asm.branch(BNE, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // Neighbouring device registers, which always take the checked way.
    ("device_span", Timer::Off, |asm, name| {
        asm.push([li(9, 9), mtspr(9, CTR), d(32, 10, 4, DEVICES)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            addi(5, 5, 7),
            fp(59, 3, 3, 2, 0, 21), // fadds f3,f3,f2
            d(32, 11, 10, 0x3004),  // interrupt mask
            add(6, 6, 5),
            d(32, 12, 10, 0x302c), // console type
            add(7, 7, 11),
            xor(8, 8, 12),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // Memory outside main RAM: the checked way finishes, and the loop goes on from it.
    ("locked_span", Timer::Off, |asm, name| {
        asm.push([li(9, 9), mtspr(9, CTR), d(32, 10, 4, LOCKED)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            fp(59, 3, 3, 2, 0, 21), // fadds f3,f3,f2
            xor(7, 7, 5),           // ends the run before it
            d(48, 0, 4, FLOATS),
            fp(59, 1, 0, 0, 0, 21), // fadds f1,f0,f0: the checked load replaces it
            addi(5, 5, 7),
            d(52, 3, 10, 0),
            d(36, 5, 10, 4),
            d(48, 1, 10, 0),
            d(32, 11, 10, 4),
            add(6, 6, 11),
            d(40, 12, 10, 2),       // lhz r12
            fp(59, 4, 4, 1, 0, 21), // fadds f4,f4,f1
            xor(8, 8, 12),
            psq(60, 4, 10, 16),
            psq(56, 6, 10, 16),
            d(36, 8, 10, 24),
            d(32, 7, 10, 24),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // The fault comes while a register the next lmw replaces is pending.
    ("fault_multiple", Timer::Off, |asm, name| {
        asm.push([li(9, 12), mtspr(9, CTR), addi(14, 4, POINTERS - 4)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            d(33, 10, 14, 4),
            addi(28, 28, 5),
            addi(5, 5, 7),
            fp(59, 4, 4, 2, 0, 21), // fadds f4,f4,f2
            d(32, 11, 10, 0),
            add(28, 28, 11),
            fp(59, 4, 0, 2, 0, 24), // fres f4,f2
            d(47, 27, 4, SCRATCH),  // stmw r27
            addi(29, 29, 1),
            d(46, 27, 4, SCRATCH), // lmw r27
            add(6, 6, 28),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // Only one path writes the floating-point registers, and the exit leaves with them.
    ("one_path", Timer::Off, |asm, name| {
        asm.push([li(9, 21), mtspr(9, CTR)]);
        asm.push([d(28, 6, 11, 4)]);
        asm.branch(BEQ, format!("{name}.loop"));
        asm.push([fp(59, 4, 4, 2, 0, 21), fp(4, 5, 5, 2, 0, 21)]);
        asm.label(format!("{name}.loop"));
        asm.push([addi(5, 5, 1), d(28, 5, 11, 1)]);
        asm.branch(BEQ, format!("{name}.even"));
        asm.push([fp(59, 1, 1, 2, 0, 21), fp(4, 3, 3, 5, 0, 21)]);
        asm.label(format!("{name}.even"));
        asm.push([add(6, 6, 5), d(28, 6, 11, 0x40)]);
        asm.branch(BNE, format!("{name}.out"));
        asm.push([fp(59, 6, 6, 1, 0, 21)]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([fp(63, 7, 0, 3, 0, 72)]); // fmr f7,f3
        asm.label(format!("{name}.out"));
        asm.push([BLR]);
    }),
    // Loops long enough to run out of their slice many times, first alone and then with
    // interrupts at the poll points.
    ("long", Timer::Off, long),
    ("interrupt", Timer::At(20), long),
    ("long_blocks", Timer::Off, long_blocks),
    ("interrupt_blocks", Timer::At(21), long_blocks),
    ("long_call", Timer::Off, long_call),
    ("interrupt_call", Timer::At(22), long_call),
    ("long_pairs", Timer::Off, long_pairs),
    ("interrupt_pairs", Timer::At(23), long_pairs),
    ("long_singles", Timer::Off, long_singles),
    ("interrupt_singles", Timer::At(24), long_singles),
    ("long_float", Timer::Off, long_float),
    ("interrupt_float", Timer::At(25), long_float),
    ("long_compare", Timer::Off, long_compare),
    ("interrupt_compare", Timer::At(26), long_compare),
    ("long_multiple", Timer::Off, long_multiple),
    ("interrupt_multiple", Timer::At(27), long_multiple),
    // Calls: one that uses memory, one whose body can run in the caller, one through CTR,
    // and one that faults while the caller has registers pending.
    ("call", Timer::Off, |asm, name| {
        asm.push([mfspr(31, LR), li(15, 20), li(16, 0)]); // mflr r31
        asm.label(format!("{name}.loop"));
        asm.push([addi(16, 16, 3), add(17, 17, 16), fp(59, 6, 6, 2, 0, 21)]);
        asm.branch(BL, "use_memory");
        asm.push([xor(18, 18, 5), fp(59, 7, 7, 1, 0, 21)]);
        asm.branch(BL, "stir");
        asm.push([xor(18, 18, 20), d(13, 15, 15, -1)]);
        asm.branch(BNE, format!("{name}.loop"));
        asm.push([mtspr(31, LR), BLR]);
    }),
    ("call_indirect", Timer::Off, |asm, name| {
        asm.push([mfspr(31, LR), li(15, 20), li(16, 0)]);
        asm.address(19, "use_memory");
        asm.label(format!("{name}.loop"));
        asm.push([addi(16, 16, 3), add(17, 17, 16), mtspr(19, CTR), BCTRL]);
        asm.push([xor(18, 18, 5), fp(59, 7, 7, 1, 0, 21), d(13, 15, 15, -1)]);
        asm.branch(BNE, format!("{name}.loop"));
        asm.push([mtspr(31, LR), BLR]);
    }),
    ("call_fault", Timer::Off, |asm, name| {
        asm.push([mfspr(31, LR), li(15, 12), addi(14, 4, POINTERS - 4)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            d(33, 10, 14, 4),
            addi(16, 16, 3),
            add(17, 17, 16),
            fp(59, 6, 6, 2, 0, 21),
        ]);
        asm.branch(BL, "use_pointer");
        asm.push([xor(18, 18, 5), d(13, 15, 15, -1)]);
        asm.branch(BNE, format!("{name}.loop"));
        asm.push([mtspr(31, LR), BLR]);
    }),
    // Instructions the runtime computes from `Machine`, between ones that use the locals.
    ("helpers", Timer::Off, |asm, name| {
        asm.push([li(9, 25), mtspr(9, CTR)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            fp(63, 1, 1, 3, 2, 29),     // fmadd f1,f1,f2,f3
            fp(59, 4, 0, 2, 0, 24),     // fres f4,f2
            fp(63, 5, 1, 4, 0, 18),     // fdiv f5,f1,f4
            fp(59, 6, 6, 5, 0, 21),     // fadds f6,f6,f5
            fp(4, 7, 6, 7, 2, 10),      // ps_sum0 f7,f6,f2,f7
            fp(63, 0, 0, 5, 0, 15),     // fctiwz f0,f5
            fp(63, 1 << 2, 1, 6, 0, 0), // fcmpu cr1,f1,f6
            d(54, 0, 4, SCRATCH),
            d(32, 11, 4, SCRATCH + 4),
            add(5, 5, 11),
            fp(63, 2, 0, 2, 0, 12), // frsp f2,f2
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // Operands that send each instruction to its helper, with the operands and a compare
    // result pending.
    ("helpers_cold", Timer::Off, |asm, name| {
        asm.push([
            li(9, 25),
            mtspr(9, CTR),
            d(15, 11, 0, 0x0407),
            d(24, 11, 11, 0x0407), // signed halves, scaled by 2^4
            mtspr(11, 913),
            d(48, 7, 4, NAN),
        ]);
        asm.label(format!("{name}.loop"));
        asm.push([
            addi(5, 5, 7),
            d(11, 3 << 2, 5, 90),       // cmpwi cr3,r5,90
            fp(59, 6, 7, 2, 0, 21),     // fadds f6,f7,f2
            fp(63, 1 << 2, 6, 2, 0, 0), // fcmpu cr1,f6,f2
        ]);
        asm.branch(BGT | 12 << 16, format!("{name}.skip")); // bgt cr3
        asm.push([fp(59, 1, 1, 2, 0, 21), d(11, 2 << 2, 5, 40)]);
        asm.label(format!("{name}.skip"));
        asm.push([
            fp(4, 4, 4, 5, 2, 29),            // ps_madd f4,f4,f2,f5
            fp(4, 3 << 2, 4, 6, 0, 64),       // ps_cmpu1 cr3,f4,f6
            fp(63, 0, 0, 6, 0, 15),           // fctiwz f0,f6
            fp(4, 3, 3, 5, 0, 21),            // ps_add f3,f3,f5
            psq(60, 3, 4, SCRATCH) | 1 << 12, // psq_st through GQR1
            psq(56, 2, 4, SCRATCH) | 1 << 12, // psq_l through GQR1
            fp(59, 5, 5, 2, 0, 21),           // fadds f5,f5,f2
            fp(63, 1, 1, 5, 0, 18),           // fdiv f1,f1,f5
            x(12, 0, 0, 19, false),           // mfcr r12
            add(6, 6, 12),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // Pairs and single lanes of every integer format and scale, in RAM and the locked cache.
    ("integer_pairs", Timer::Off, |asm, name| {
        asm.push([
            li(9, 128),
            mtspr(9, CTR),
            d(32, 10, 4, LOCKED),
            d(48, 7, 4, NAN),
            li(11, 0),
        ]);
        asm.label(format!("{name}.loop"));
        asm.push([
            // The type is 4 to 7, the scale 5 more each time, the same for loads and stores.
            addi(11, 11, 0x0501),
            d(28, 11, 14, 0x3f07),
            d(24, 14, 14, 4),
            20 << 26 | 14 << 21 | 14 << 16 | 16 << 11 | 15 << 1, // rlwimi r14,r14,16,0,15
            mtspr(14, 913),
            fp(4, 3, 3, 5, 0, 21), // ps_add f3,f3,f5
            fp(4, 4, 3, 5, 0, 20), // ps_sub f4,f3,f5
            fp(4, 4, 0, 4, 0, 40), // ps_neg f4,f4
            psq(60, 3, 10, 0) | 1 << 12,
            psq(60, 4, 10, 6) | 9 << 12,
            psq(60, 7, 10, 8) | 1 << 12,
            psq(60, 4, 4, SCRATCH) | 1 << 12,
            d(32, 12, 10, 0),
            xor(5, 5, 12),
            d(32, 12, 10, 4),
            add(5, 5, 12),
            d(32, 12, 10, 8),
            add(5, 5, 12),
            d(32, 12, 4, SCRATCH),
            xor(5, 5, 12),
            psq(56, 1, 4, SCRATCH) | 1 << 12,
            psq(56, 2, 4, SEEDS + 5) | 1 << 12,
            psq(56, 0, 4, SEEDS + 30) | 9 << 12,
            psq(56, 6, 10, 0) | 1 << 12,
        ]);
        for r in [0, 1, 2, 6] {
            asm.push([
                fp(4, 31, r, r, 0, 624), // ps_merge11 f31,fr,fr
                d(54, r, 4, SCRATCH + 8),
                d(54, 31, 4, SCRATCH + 16),
            ]);
            for at in [8, 12, 16, 20] {
                asm.push([d(32, 12, 4, SCRATCH + at), xor(6, 6, 12), add(6, 6, 5)]);
            }
        }
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // Pairs and single lanes of floats, in RAM and the locked cache: values that a store
    // rounds, and a NaN in either lane.
    ("float_pairs", Timer::Off, |asm, name| {
        asm.push([
            li(9, 12),
            mtspr(9, CTR),
            d(32, 10, 4, LOCKED),
            d(48, 7, 4, NAN),
            addi(14, 4, FLOATS),
            d(50, 2, 4, WIDE), // lfd f2
        ]);
        asm.label(format!("{name}.loop"));
        asm.push([
            psq(56, 1, 14, 0),
            psq(56, 3, 14, 4) | 8 << 12,
            addi(14, 14, 4),
            fp(4, 4, 1, 7, 0, 528), // ps_merge00 f4,f1,f7
            fp(4, 6, 7, 3, 0, 528), // ps_merge00 f6,f7,f3
            fp(4, 8, 2, 1, 0, 528), // ps_merge00 f8,f2,f1
        ]);
        for r in [1, 3, 4, 6, 8] {
            for base in [4, 10] {
                let at = if base == 4 { SCRATCH } else { 32 };
                asm.push([
                    psq(60, r, base, at),
                    psq(60, r, base, at + 8) | 8 << 12,
                    psq(56, 9, base, at),
                    psq(56, 31, base, at + 8) | 8 << 12,
                    d(54, 9, 4, SCRATCH + 16), // stfd f9
                    d(54, 31, 4, SCRATCH + 24),
                    fp(4, 9, 9, 31, 0, 624), // ps_merge11 f9,f9,f31
                    psq(60, 9, 4, SCRATCH + 32),
                ]);
                for word in [0, 4, 8, 16, 20, 24, 28, 32, 36] {
                    asm.push([d(32, 12, 4, SCRATCH + word), xor(5, 5, 12), add(6, 6, 5)]);
                }
            }
        }
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // Runs of float operations that full code checks once, between scalar moves, which keep
    // the second half of their destination.
    ("run_moves", Timer::Off, |asm, name| {
        asm.push([li(9, 6), mtspr(9, CTR), addi(14, 4, FLOATS)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            psq(56, 6, 14, 24),
            addi(14, 14, 4),
            d(48, 1, 14, 0),
            d(48, 2, 14, 8),
            fp(63, 1, 0, 2, 0, 72),  // fmr f1,f2
            fp(59, 3, 1, 2, 0, 21),  // fadds f3,f1,f2
            fp(63, 6, 0, 3, 0, 40),  // fneg f6,f3
            fp(59, 4, 1, 3, 2, 29),  // fmadds f4,f1,f2,f3
            fp(63, 4, 0, 4, 0, 136), // fnabs f4,f4
            d(52, 4, 4, SCRATCH),
            d(52, 6, 4, SCRATCH + 4),
            add(5, 5, 14),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // A run whose input is no single: rounding it first would change the sum.
    ("run_wide", Timer::Off, |asm, name| {
        asm.push([li(9, 5), mtspr(9, CTR)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            psq(56, 2, 4, TINY),
            d(50, 2, 4, WIDE), // lfd f2
            addi(5, 5, 1),
            d(48, 1, 4, TINY),
            fp(4, 3, 2, 1, 0, 21), // ps_add f3,f2,f1
            fp(4, 4, 3, 1, 1, 29), // ps_madd f4,f3,f1,f1
            psq(60, 4, 4, SCRATCH),
            add(6, 6, 5),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // A fault after part of a run has finished.
    ("fault_run", Timer::Off, |asm, name| {
        asm.push([
            li(9, 12),
            mtspr(9, CTR),
            addi(14, 4, POINTERS - 4),
            addi(15, 4, FLOATS),
        ]);
        asm.label(format!("{name}.loop"));
        asm.push([
            d(33, 10, 14, 4),
            addi(5, 5, 1),
            psq(56, 1, 15, 0),
            fp(4, 2, 1, 5, 0, 21), // ps_add f2,f1,f5
            psq(56, 3, 10, 0),
            fp(4, 4, 3, 2, 1, 29),  // ps_madd f4,f3,f1,f2
            fp(4, 1, 4, 3, 0, 560), // ps_merge01 f1,f4,f3
            psq(60, 4, 4, SCRATCH),
            psq(60, 1, 10, 16),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // Moves, merges and stores keep every bit of a signalling NaN.
    ("signalling", Timer::Off, |asm, name| {
        asm.push([li(9, 5), mtspr(9, CTR)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            d(48, 7, 4, SIGNALLING),
            addi(5, 5, 1),
            psq(56, 6, 4, SIGNALLING - 4),
            xor(8, 8, 5),
            fp(4, 5, 0, 7, 0, 40),  // ps_neg f5,f7
            fp(4, 3, 6, 5, 0, 592), // ps_merge10 f3,f6,f5
            fp(63, 2, 0, 7, 0, 72), // fmr f2,f7
            d(52, 5, 4, SCRATCH),
            d(54, 7, 4, SCRATCH + 8),
            psq(60, 3, 4, SCRATCH + 16),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // Singles that only the checked way can load keep every bit for the instructions after it.
    ("signalling_locked", Timer::Off, |asm, name| {
        asm.push([
            li(9, 5),
            mtspr(9, CTR),
            d(32, 10, 4, LOCKED),
            d(32, 11, 4, SIGNALLING),
            d(36, 11, 10, 0),
            d(36, 11, 10, 12),
            d(32, 11, 4, TINY),
            d(36, 11, 10, 4),
            d(36, 11, 10, 8),
        ]);
        asm.label(format!("{name}.loop"));
        asm.push([
            psq(56, 6, 10, 0),
            addi(5, 5, 1),
            psq(60, 6, 4, SCRATCH),
            xor(8, 8, 5),
            psq(56, 7, 10, 8),
            addi(5, 5, 1),
            fp(4, 3, 6, 7, 0, 560), // ps_merge01 f3,f6,f7
            psq(60, 3, 10, 16),
            xor(8, 8, 5),
            d(48, 2, 10, 12),
            addi(5, 5, 1),
            d(52, 2, 4, SCRATCH + 8),
            fp(59, 1, 2, 5, 0, 21), // fadds f1,f2,f5
            d(32, 11, 4, SCRATCH),
            add(6, 6, 11),
            d(32, 11, 4, SCRATCH + 8),
            add(7, 7, 11),
            d(32, 11, 10, 16),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // Paired and integer registers together, with an exit in the middle.
    ("pairs_exit", Timer::Off, |asm, name| {
        asm.push([
            li(9, 30),
            mtspr(9, CTR),
            addi(14, 4, FLOATS),
            addi(15, 4, SCRATCH),
        ]);
        asm.label(format!("{name}.loop"));
        asm.push([
            psq(56, 1, 14, 0),
            psq(56, 2, 14, 8),
            fp(4, 3, 1, 3, 2, 29),  // ps_madd f3,f1,f2,f3
            fp(4, 4, 3, 2, 1, 10),  // ps_sum0 f4,f3,f1,f2
            fp(4, 5, 1, 0, 2, 12),  // ps_muls0 f5,f1,f2
            fp(4, 6, 4, 5, 0, 528), // ps_merge00 f6,f4,f5
            addi(5, 5, 9),
            x(0, 5, 7, 0, false),
        ]);
        asm.branch(BGT, format!("{name}.out"));
        asm.push([
            psq(60, 6, 15, 0),
            psq(60, 3, 15, 8),
            addi(15, 15, 16),
            xor(8, 8, 5),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.label(format!("{name}.out"));
        asm.push([BLR]);
    }),
    // A small leaf that a caller may run itself stores through a pointer that faults, with
    // writes of its own and of the caller's pending.
    ("fault_leaf_store", Timer::Off, |asm, name| {
        asm.push([
            mfspr(31, LR),
            li(9, 12),
            mtspr(9, CTR),
            addi(14, 4, POINTERS - 4),
        ]);
        asm.label(format!("{name}.loop"));
        asm.push([d(33, 10, 14, 4), addi(6, 6, 5), xor(8, 8, 6)]);
        asm.branch(BL, "store_pointer");
        asm.push([add(7, 7, 19), xor(8, 8, 5)]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([mtspr(31, LR), BLR]);
    }),
    // The same kind of leaf in a loop that interrupts stop anywhere, the leaf included.
    ("interrupt_leaf", Timer::At(40), |asm, name| {
        asm.push([mfspr(31, LR), li(15, 6000)]);
        asm.label(format!("{name}.loop"));
        asm.push([addi(16, 16, 3), addi(10, 4, SCRATCH + 64)]);
        asm.branch(BL, "store_pointer");
        asm.push([xor(8, 8, 19), d(13, 15, 15, -1)]);
        asm.branch(BNE, format!("{name}.loop"));
        asm.push([mtspr(31, LR), BLR]);
    }),
    // Calls to a region without a direct function, and to one that transfers to it, with
    // registers pending. The caller goes on after each in place.
    ("outside", Timer::Off, |asm, name| outside(asm, name, 20)),
    ("interrupt_outside", Timer::At(31), |asm, name| {
        outside(asm, name, 6000);
    }),
    // Multiple-register transfers move `Machine`'s copies while others stay in locals.
    ("multiple", Timer::Off, |asm, name| {
        asm.push([li(9, 10), mtspr(9, CTR)]);
        asm.label(format!("{name}.loop"));
        asm.push([
            addi(27, 27, 1),
            addi(30, 30, 3),
            d(47, 26, 4, SCRATCH), // stmw r26
            add(5, 5, 30),
            addi(28, 28, 5),
            d(46, 27, 4, SCRATCH + 4), // lmw r27: r28 goes back
            xor(26, 26, 28),
        ]);
        asm.branch(BDNZ, format!("{name}.loop"));
        asm.push([BLR]);
    }),
    // A loop in a loop, with a register the inner one only reads and one it only writes.
    ("nested", Timer::Off, |asm, name| {
        asm.push([li(15, 9)]);
        asm.label(format!("{name}.outer"));
        asm.push([li(9, 5), mtspr(9, CTR), addi(16, 16, 11)]);
        asm.label(format!("{name}.inner"));
        asm.push([add(17, 17, 16), addi(21, 17, 2), x(0, 17, 7, 0, false)]);
        asm.branch(BGT, format!("{name}.next"));
        asm.push([xor(8, 8, 17)]);
        asm.label(format!("{name}.next"));
        asm.push([addi(22, 22, 1)]);
        asm.branch(BDNZ, format!("{name}.inner"));
        asm.push([add(5, 5, 21), d(13, 15, 15, -1)]);
        asm.branch(BNE, format!("{name}.outer"));
        asm.push([BLR]);
    }),
];

fn outside(asm: &mut Asm, name: &str, rounds: i32) {
    asm.push([mfspr(31, LR), li(15, rounds)]);
    asm.label(format!("{name}.loop"));
    asm.push([addi(16, 16, 3), fp(59, 6, 2, 3, 0, 21)]);
    asm.branch(BL, "poll");
    asm.push([xor(8, 8, 11), add(17, 17, 12)]);
    asm.branch(BL, "stir_poll");
    asm.push([add(18, 18, 20), d(13, 15, 15, -1)]);
    asm.branch(BNE, format!("{name}.loop"));
    asm.push([mtspr(31, LR), BLR]);
}

fn long(asm: &mut Asm, name: &str) {
    asm.push([li(9, 30000), mtspr(9, CTR)]);
    asm.label(format!("{name}.loop"));
    asm.push([addi(5, 5, 3), xor(8, 8, 5), add(6, 6, 8)]);
    asm.branch(BDNZ, format!("{name}.loop"));
    asm.push([BLR]);
}

fn long_blocks(asm: &mut Asm, name: &str) {
    asm.push([li(9, 20000), mtspr(9, CTR)]);
    asm.label(format!("{name}.loop"));
    asm.push([addi(5, 5, 3), xor(8, 8, 5), d(28, 8, 11, 4)]);
    asm.branch(BEQ, format!("{name}.skip"));
    asm.push([add(6, 6, 8), x(7, 7, 6, 10, false)]); // addc r7,r7,r6
    asm.label(format!("{name}.skip"));
    asm.push([d(37, 5, 4, SCRATCH), addi(4, 4, -SCRATCH)]); // stwu r5
    asm.branch(BDNZ, format!("{name}.loop"));
    asm.push([BLR]);
}

fn long_call(asm: &mut Asm, name: &str) {
    asm.push([mfspr(31, LR), li(15, 6000), li(16, 0)]);
    asm.label(format!("{name}.loop"));
    asm.push([addi(16, 16, 3), add(17, 17, 16), fp(59, 6, 2, 3, 0, 21)]);
    asm.branch(BL, "use_memory");
    asm.push([xor(18, 18, 5), d(13, 15, 15, -1)]);
    asm.branch(BNE, format!("{name}.loop"));
    asm.push([mtspr(31, LR), BLR]);
}

/// Every operand of the sum is proven to hold singles only as long as no service intervenes.
fn long_pairs(asm: &mut Asm, name: &str) {
    asm.push([
        li(9, 9000),
        mtspr(9, CTR),
        psq(56, 1, 4, FLOATS),
        psq(56, 3, 4, FLOATS + 8),
    ]);
    asm.label(format!("{name}.loop"));
    asm.push([
        fp(4, 2, 1, 3, 0, 21), // ps_add f2,f1,f3
        fp(4, 3, 2, 0, 5, 25), // ps_mul f3,f2,f5
        addi(5, 5, 1),
        psq(60, 2, 4, SCRATCH),
        fp(4, 4, 2, 4, 3, 29), // ps_madd f4,f2,f3,f4
        fp(4, 4, 4, 0, 5, 25), // ps_mul f4,f4,f5
    ]);
    asm.branch(BDNZ, format!("{name}.loop"));
    asm.push([BLR]);
}

fn long_singles(asm: &mut Asm, name: &str) {
    asm.push([
        li(9, 9000),
        mtspr(9, CTR),
        d(48, 1, 4, FLOATS),
        d(48, 3, 4, FLOATS + 4),
    ]);
    asm.label(format!("{name}.loop"));
    asm.push([
        fp(59, 2, 1, 3, 0, 21), // fadds f2,f1,f3
        fp(59, 3, 2, 0, 5, 25), // fmuls f3,f2,f5
        d(28, 9, 11, 1),
    ]);
    asm.branch(BEQ, format!("{name}.skip"));
    asm.push([fp(59, 4, 4, 3, 0, 20), addi(5, 5, 1)]); // fsubs f4,f4,f3
    asm.label(format!("{name}.skip"));
    asm.push([d(52, 4, 4, SCRATCH), xor(9, 9, 5)]);
    asm.branch(BDNZ, format!("{name}.loop"));
    asm.push([BLR]);
}

/// Only pairs change until the end of an iteration.
fn long_float(asm: &mut Asm, name: &str) {
    asm.push([li(9, 20000), mtspr(9, CTR)]);
    asm.label(format!("{name}.loop"));
    asm.push([
        psq(56, 1, 4, FLOATS),
        fp(4, 2, 1, 3, 0, 21), // ps_add f2,f1,f3
        fp(4, 3, 2, 0, 5, 25), // ps_mul f3,f2,f5
        fp(4, 4, 4, 5, 3, 29), // ps_madd f4,f4,f3,f5
        psq(60, 2, 4, SCRATCH),
        addi(5, 5, 1),
    ]);
    asm.branch(BDNZ, format!("{name}.loop"));
    asm.push([BLR]);
}

/// The loop ends on a compare that nothing else reads.
fn long_compare(asm: &mut Asm, name: &str) {
    asm.push([li(5, 0), li(9, 20000)]);
    asm.label(format!("{name}.loop"));
    asm.push([
        addi(5, 5, 1),
        xor(8, 8, 5),
        add(6, 6, 8),
        x(0, 5, 9, 0, false), // cmpw r5,r9
    ]);
    asm.branch(BNE, format!("{name}.loop"));
    asm.push([BLR]);
}

/// Transfers of several registers keep this from the specialized loops.
fn long_multiple(asm: &mut Asm, name: &str) {
    asm.push([
        li(9, 8000),
        mtspr(9, CTR),
        d(48, 1, 4, FLOATS),
        d(48, 3, 4, FLOATS + 4),
    ]);
    asm.label(format!("{name}.loop"));
    asm.push([
        addi(30, 30, 3),
        d(47, 29, 4, SCRATCH),  // stmw r29
        fp(59, 2, 1, 3, 0, 21), // fadds f2,f1,f3
        fp(59, 3, 2, 0, 5, 25), // fmuls f3,f2,f5
        addi(5, 5, 7),
        d(46, 29, 4, SCRATCH), // lmw r29
        add(6, 6, 30),
    ]);
    asm.branch(BDNZ, format!("{name}.loop"));
    asm.push([BLR]);
}

/// The program, and the names of its records' cases in the order it runs them.
fn program() -> (Vec<u32>, Vec<String>) {
    let mut asm = Asm::default();
    let mut runs = Vec::new();
    load_word(&mut asm.code, 4, DATA);
    // Map the locked cache, then turn it on.
    load_word(&mut asm.code, 5, 0xe000_0002);
    asm.push([mtspr(5, 543)]);
    load_word(&mut asm.code, 5, 0xe000_01fe);
    asm.push([mtspr(5, 542), 0x4c00_012c]); // isync
    load_word(
        &mut asm.code,
        5,
        alchemii_ppc::HID2_PSE | alchemii_ppc::HID2_LCE,
    );
    asm.push([mtspr(5, 920), li(5, 0), mtspr(5, 912)]);
    // Install the handler, and a stub for each vector that records r3 up first.
    for vector in [0x300u32, 0x600, 0x900] {
        let at = 0x8000_0000 | vector;
        load_word(&mut asm.code, 3, at);
        let stub = [
            d(47, 3, 2, 0),
            li(3, vector as i32),
            B | (HANDLER - (at + 8)) & 0x03ff_fffc,
        ];
        for (i, word) in stub.into_iter().enumerate() {
            load_word(&mut asm.code, 5, word);
            asm.push([d(36, 5, 3, 4 * i as i32)]);
        }
    }
    load_word(&mut asm.code, 3, HANDLER);
    for (i, word) in handler().into_iter().enumerate() {
        load_word(&mut asm.code, 5, word);
        asm.push([d(36, 5, 3, 4 * i as i32)]);
    }
    load_word(&mut asm.code, 5, NEVER);
    asm.push([mtspr(5, DEC), li(5, 0), mtspr(5, COUNT)]);
    load_word(&mut asm.code, 5, DATA + GOOD as u32);
    asm.push([mtspr(5, RETRY)]);
    // Enabling interrupts may deliver one the decrementer left at start-up. Its record is
    // overwritten by the first case's.
    load_word(&mut asm.code, 2, LOG);
    asm.push([
        x(0, 0, 0, 83, false),
        d(24, 0, 0, 0xa000),
        x(0, 0, 0, 146, false),
    ]);
    load_word(&mut asm.code, 2, LOG);

    for big in [false, true] {
        for &(case, timer, _) in CASES {
            let name = format!("{case}{}", if big { "_big" } else { "" });
            load_word(&mut asm.code, 4, DATA);
            asm.branch(BL, "seed");
            if let Timer::At(interval) = timer {
                asm.push([
                    li(3, INTERRUPTS),
                    mtspr(3, COUNT),
                    li(3, interval),
                    mtspr(3, INTERVAL),
                    mtspr(3, DEC),
                ]);
            }
            asm.branch(BL, name.clone());
            asm.branch(BL, "record");
            runs.push(name);
        }
    }

    // Compare the log with the words the reference left in the data section.
    load_word(&mut asm.code, 4, DATA);
    asm.push([d(32, 5, 4, EXPECTED_WORDS), li(1, 42), d(11, 0, 5, 0)]);
    asm.branch(BEQ, "park");
    load_word(&mut asm.code, 6, LOG | 0x8000_0000);
    asm.push([addi(7, 4, EXPECTED as i32), li(8, 0)]);
    asm.label("compare");
    asm.push([d(32, 9, 6, 0), d(32, 10, 7, 0), x(0, 9, 10, 32, false)]);
    asm.branch(BNE, "different");
    asm.push([
        addi(6, 6, 4),
        addi(7, 7, 4),
        addi(8, 8, 1),
        x(0, 8, 5, 0, false),
    ]);
    asm.branch(BNE, "compare");
    asm.branch(B, "park");
    asm.label("different");
    asm.push([addi(1, 8, 0x1000)]);
    asm.label("park");
    asm.push([B]);

    asm.label("seed");
    asm.push([d(46, 5, 4, SEEDS)]);
    asm.push((0..8).map(|r| psq(56, r, 4, FLOATS + 8 * r as i32)));
    asm.push([
        li(0, 0x55),
        mtspr(0, XER),
        x(5, 0, 0, 144, false) | 0xff << 12, // mtcrf 255,r5
        BLR,
    ]);

    asm.label("record");
    asm.push([
        d(15, 13, 2, 0x8000u16 as i16 as i32), // addis r13,r2,0x8000
        d(47, 3, 13, 0),
        d(36, 0, 13, 116),
        x(3, 0, 0, 19, false),
        d(36, 3, 13, 132),
        mfspr(3, XER),
        d(36, 3, 13, 136),
        mfspr(3, CTR),
        d(36, 3, 13, 144),
        li(3, 0),
        d(36, 3, 13, 120),
    ]);
    asm.push(record_floats(13));
    load_word(&mut asm.code, 3, NEVER);
    asm.push([mtspr(3, DEC), addi(2, 2, RECORD), BLR]);

    // A callee that reads, changes and stores registers of both kinds.
    asm.label("use_memory");
    asm.push([
        d(32, 5, 4, GOOD),
        add(5, 5, 16),
        d(36, 5, 4, SCRATCH + 32),
        fp(59, 1, 2, 5, 0, 21),
        d(52, 1, 4, SCRATCH + 36),
        BLR,
    ]);
    // One with no memory access. Nothing else writes r20.
    asm.label("stir");
    asm.push([xor(20, 5, 16), addi(20, 20, 1), x(0, 20, 16, 0, false), BLR]);
    asm.label("use_pointer");
    asm.push([addi(5, 5, 2), d(32, 11, 10, 0), add(5, 5, 11), BLR]);

    // A polling loop has no direct function. This one always finds its value.
    asm.label("stir_poll");
    asm.push([xor(20, 20, 16), addi(5, 5, 1)]);
    asm.branch(B, "poll");
    asm.push([0]); // keeps the two in separate regions
    asm.label("poll");
    asm.push([
        d(32, 11, 4, GOOD),
        addi(12, 11, 1),
        d(11, 0, 11, 0), // cmpwi r11,0
        BEQ | 0xfff4,
        BLR,
    ]);
    // Nothing else writes r19. The store comes between two changes of r5.
    asm.label("store_pointer");
    asm.push([
        d(42, 19, 4, GOOD), // lha r19
        addi(5, 5, 9),
        d(36, 5, 10, 16),
        d(44, 5, 4, SCRATCH + 48), // sth r5
        d(34, 11, 4, GOOD + 3),    // lbz r11
        add(5, 5, 11),
        BLR,
    ]);

    for big in [false, true] {
        for &(case, _, body) in CASES {
            let name = format!("{case}{}", if big { "_big" } else { "" });
            function(&mut asm, &name, big, &body);
        }
    }
    (asm.finish(), runs)
}

/// The data section, with the words every record must hold once the reference has run.
fn data(expected: &[u8]) -> Vec<u8> {
    let mut data = vec![0u8; EXPECTED];
    let mut put = |at: i32, word: u32| {
        data[at as usize..at as usize + 4].copy_from_slice(&word.to_be_bytes());
    };
    put(EXPECTED_WORDS, (expected.len() / 4) as u32);
    for i in 0..27 {
        put(SEEDS + 4 * i, 0x0102_0304u32.wrapping_mul(2 * i as u32 + 3));
    }
    for (i, value) in [
        1.5f32, 0.75, 1.0009766, 3.25, 0.5, -2.0, 1.25, 7.0, 0.1, 0.3, 0.499, 0.2, 11.0, 0.01, 3.0,
        5.5,
    ]
    .into_iter()
    .enumerate()
    {
        put(FLOATS + 4 * i as i32, value.to_bits());
    }
    let good = DATA + GOOD as u32;
    for i in 0..12 {
        // One pointer faults, and every third is misaligned for
        // floating-point accesses.
        let pointer = match i {
            6 => 0x6000_0000,
            _ if i % 3 == 2 => good + 2,
            _ => good + 8 * (i % 3),
        };
        put(POINTERS + 4 * i as i32, pointer);
    }
    for i in 0..8 {
        put(GOOD + 4 * i, (1.5f32 + i as f32).to_bits());
    }
    let wide = 1.000_000_000_123f64.to_bits();
    put(WIDE, (wide >> 32) as u32);
    put(WIDE + 4, wide as u32);
    put(DEVICES, 0xcc00_0000);
    put(NAN, 0x7fc0_1200);
    put(LOCKED, 0xe000_0000);
    put(SIGNALLING, 0xff81_2345);
    put(TINY, (-24f32).exp2().to_bits());
    put(TINY + 4, 0.5f32.to_bits());
    data.extend(expected);
    data
}

struct NullHost;
impl Host for NullHost {}

const CYCLES: u64 = 40_000_000;

/// Run the program in the reference evaluator and return its log.
fn reference(root: &Path, code: &[u32], expected: &[u8]) -> (u32, Vec<u8>) {
    fixture_with_data_address(root, code, &data(expected), DATA);
    let mut machine = desktop::boot(
        &mut Disc::open(&root.join("extracted")).unwrap(),
        Config::new(Profile::GameCube),
        HardwareConfig::default(),
        Vec::new(),
        NullHost,
    )
    .unwrap();
    machine.run(CYCLES);
    let parked = ENTRY + 4 * code.iter().position(|&word| word == B).unwrap() as u32;
    assert_eq!(machine.cpu.pc, parked, "the reference did not park");
    let size = (machine.cpu.gpr[2] - LOG) as usize;
    let log = machine.ram(LOG, size).unwrap().to_vec();
    (machine.cpu.gpr[1], log)
}

#[test]
fn loops_publish_every_register_wherever_they_stop() {
    let temp = Scratch::new();
    let root = temp.path();
    let (code, runs) = program();
    let (_, log) = reference(root, &code, &[]);
    let word = |at: usize| u32::from_be_bytes(log[at..at + 4].try_into().unwrap());
    // Name each record after the case it belongs to. Faults and interrupts come before the
    // record the case's caller makes.
    let mut names = Vec::new();
    let mut run = runs.iter();
    let mut faults = 0;
    let mut misaligned = 0;
    let mut interrupts = 0;
    let mut current = run.next();
    for at in (0..log.len()).step_by(RECORD as usize) {
        let case = current.expect("a case for every record");
        let cause = match word(at + 120) {
            0x300 => {
                faults += 1;
                "fault in "
            }
            0x600 => {
                misaligned += 1;
                "misaligned access in "
            }
            0x900 => {
                interrupts += 1;
                "interrupt in "
            }
            _ => {
                current = run.next();
                "after "
            }
        };
        names.push(format!("{cause}{case}"));
    }
    assert!(current.is_none(), "every case makes a record");
    assert_eq!(faults, 18, "each faulting loop faults once");
    assert!(misaligned > 0);
    assert_eq!(
        interrupts,
        20 * INTERRUPTS,
        "each timed loop takes every interrupt"
    );
    let (verdict, again) = reference(root, &code, &log);
    assert_eq!(verdict, 42, "the program accepts its own log");
    assert!(
        again == log,
        "the expected words are not part of the program's state"
    );

    let disc = root.join("extracted");
    for (name, play, tiers) in NAMED_PLAY_BUILDS {
        let out = root.join(name);
        let mut build = common::alchemii();
        build
            .arg("build")
            .arg(&disc)
            .args(["--target", "web", "--out"])
            .arg(&out)
            .arg("--storage")
            .arg(root.join("library"))
            .env("CARGO_TARGET_DIR", shared_target());
        if play {
            build.arg("--play");
        }
        if let Some(tiers) = tiers {
            build.args(["--play-tiers", tiers]);
        }
        let built = build.output().unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let site = if play {
            out.join("play-v2")
        } else {
            out.clone()
        };
        let prefix = out.join("run");
        let ran = Command::new("node")
            .arg("--stack-size=984")
            .arg(site.join("node-check.mjs"))
            .arg(&disc)
            .arg(&prefix)
            .args(["--cycles", &CYCLES.to_string()])
            .output()
            .unwrap();
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(out.join("run-report.json")).unwrap()).unwrap();
        assert!(
            report["translated"].as_u64().unwrap() > 1_000_000,
            "{report}"
        );
        let verdict = report["sp"].as_u64().unwrap() as usize;
        if verdict != 42 {
            let index = verdict.wrapping_sub(0x1000);
            let record = index / (RECORD as usize / 4);
            panic!(
                "{name}: byte {} of the record {} differs from the reference's {:#010x}: {report}",
                index * 4 % RECORD as usize,
                names.get(record).map_or("(none)", String::as_str),
                word(index * 4),
            );
        }
    }
}

fn shared_target() -> std::path::PathBuf {
    Path::new(env!("CARGO_BIN_EXE_alchemii"))
        .parent()
        .expect("binary directory")
        .join("direct-wasm-games")
}
