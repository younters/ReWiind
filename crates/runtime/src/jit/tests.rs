use crate::{Bus, BusRead, BusWrite, Config, Machine, NullBus, Profile, Stop, ppc};
use ppc::State as _;

const CODE_PHYS: u32 = 0x4000;
const CODE_EA: u32 = 0x8000_4000;
const DATA_PHYS: u32 = 0x8000;
const DATA_EA: u32 = 0x8000_8000;

fn make_machine(program: &[u32], jit: bool, threshold: u16) -> Machine {
    let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
    m.map_boot_memory();
    let bytes: Vec<u8> = program.iter().flat_map(|w| w.to_be_bytes()).collect();
    m.write_physical(CODE_PHYS, &bytes).unwrap();
    m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_FP;
    m.cpu.pc = CODE_EA;
    if jit {
        m.set_jit(true);
        m.set_jit_threshold(threshold);
    }
    m
}

fn assert_same_state(jit_m: &Machine, ref_m: &Machine, context: &str) {
    assert_eq!(jit_m.cpu, ref_m.cpu, "{context}: cpu mismatch");
    assert_eq!(jit_m.time, ref_m.time, "{context}: time mismatch");
    assert_eq!(
        (jit_m.tb, jit_m.fraction),
        (ref_m.tb, ref_m.fraction),
        "{context}: clock mismatch"
    );
    assert_eq!(
        jit_m.interval, ref_m.interval,
        "{context}: interval mismatch"
    );
    assert_eq!(
        jit_m.last_exception, ref_m.last_exception,
        "{context}: exception mismatch"
    );
    assert_eq!(
        &jit_m.mem1[DATA_PHYS as usize..DATA_PHYS as usize + 0x400],
        &ref_m.mem1[DATA_PHYS as usize..DATA_PHYS as usize + 0x400],
        "{context}: data RAM mismatch"
    );
}

// --- PowerPC instruction encoders for test fixtures ---

const fn d_form(op: u32, rt: u32, ra: u32, d: i16) -> u32 {
    (op << 26) | ((rt & 31) << 21) | ((ra & 31) << 16) | ((d as u16) as u32)
}

const fn x_form(op: u32, rt: u32, ra: u32, rb: u32, xo: u32, rc: bool) -> u32 {
    (op << 26) | ((rt & 31) << 21) | ((ra & 31) << 16) | ((rb & 31) << 11) | (xo << 1) | rc as u32
}

const fn xo_form(rt: u32, ra: u32, rb: u32, oe: bool, xo: u32, rc: bool) -> u32 {
    (31 << 26)
        | ((rt & 31) << 21)
        | ((ra & 31) << 16)
        | ((rb & 31) << 11)
        | ((oe as u32) << 10)
        | (xo << 1)
        | rc as u32
}

const fn m_form(op: u32, rs: u32, ra: u32, sh: u32, mb: u32, me: u32, rc: bool) -> u32 {
    (op << 26)
        | ((rs & 31) << 21)
        | ((ra & 31) << 16)
        | ((sh & 31) << 11)
        | ((mb & 31) << 6)
        | ((me & 31) << 1)
        | rc as u32
}

const fn b_rel(delta: i32, lk: bool) -> u32 {
    (18 << 26) | ((delta as u32) & 0x03ff_fffc) | lk as u32
}

const fn bc_rel(bo: u32, bi: u32, delta: i16, lk: bool) -> u32 {
    (16 << 26) | ((bo & 31) << 21) | ((bi & 31) << 16) | ((delta as u32) & 0xfffc) | lk as u32
}

const fn mtspr(spr: u32, rs: u32) -> u32 {
    let lo = spr & 31;
    let hi = (spr >> 5) & 31;
    x_form(31, rs, lo, hi, 467, false)
}

const fn mfspr(rt: u32, spr: u32) -> u32 {
    let lo = spr & 31;
    let hi = (spr >> 5) & 31;
    x_form(31, rt, lo, hi, 339, false)
}

#[test]
fn jit_alu_carry_overflow_shift_rotate_and_cr_match_evaluator() {
    // Exercise every integer ALU op, carry/overflow edge cases, shifts 0..63,
    // divides including 0 and INT_MIN / -1, rotates, compares, CR logic, and SPR moves.
    let program = [
        // Add/sub with carry & overflow edge cases
        xo_form(5, 3, 4, true, 266, true),    // addo. r5, r3, r4
        xo_form(6, 3, 4, true, 10, true),     // addco. r6, r3, r4
        xo_form(7, 5, 6, true, 138, true),    // addeo. r7, r5, r6
        xo_form(8, 3, 0, true, 202, true),    // addzeo. r8, r3
        xo_form(9, 4, 0, true, 234, true),    // addmeo. r9, r4
        xo_form(10, 3, 4, true, 40, true),    // subfo. r10, r3, r4
        xo_form(11, 3, 4, true, 8, true),     // subfco. r11, r3, r4
        xo_form(12, 10, 11, true, 136, true), // subfeo. r12, r10, r11
        xo_form(13, 3, 0, true, 200, true),   // subfzeo. r13, r3
        xo_form(14, 4, 0, true, 232, true),   // subfmeo. r14, r4
        xo_form(15, 3, 0, true, 104, true),   // nego. r15, r3
        d_form(12, 16, 3, -1),                // addic r16, r3, -1
        d_form(13, 17, 4, 1),                 // addic. r17, r4, 1
        d_form(8, 18, 3, 0x7fff),             // subfic r18, r3, 0x7fff
        // Multiply / divide (including overflow and divide-by-zero)
        d_form(7, 19, 3, -17),              // mulli r19, r3, -17
        xo_form(20, 3, 4, true, 235, true), // mullwo. r20, r3, r4
        xo_form(21, 3, 4, false, 75, true), // mulhw. r21, r3, r4
        xo_form(22, 3, 4, false, 11, true), // mulhwu. r22, r3, r4
        xo_form(23, 3, 4, true, 491, true), // divwo. r23, r3, r4
        xo_form(24, 3, 4, true, 459, true), // divwuo. r24, r3, r4
        // Logical ops
        x_form(31, 3, 25, 4, 28, true),  // and. r25, r3, r4
        x_form(31, 3, 26, 4, 60, true),  // andc. r26, r3, r4
        x_form(31, 3, 27, 4, 444, true), // or. r27, r3, r4
        x_form(31, 3, 28, 4, 412, true), // orc. r28, r3, r4
        x_form(31, 3, 29, 4, 316, true), // xor. r29, r3, r4
        x_form(31, 3, 30, 4, 284, true), // eqv. r30, r3, r4
        x_form(31, 3, 31, 4, 476, true), // nand. r31, r3, r4
        x_form(31, 5, 25, 6, 124, true), // nor. r25, r5, r6
        // Shifts (including >= 32 and negative sraw/srawi for XER_CA)
        x_form(31, 3, 26, 4, 24, true),   // slw. r26, r3, r4
        x_form(31, 3, 27, 4, 536, true),  // srw. r27, r3, r4
        x_form(31, 3, 28, 4, 792, true),  // sraw. r28, r3, r4
        x_form(31, 3, 29, 31, 824, true), // srawi. r29, r3, 31
        // Extend / cntlzw / rotate
        x_form(31, 3, 30, 0, 954, true),    // extsb. r30, r3
        x_form(31, 3, 31, 0, 922, true),    // extsh. r31, r3
        x_form(31, 3, 25, 0, 26, true),     // cntlzw. r25, r3
        m_form(21, 3, 26, 13, 5, 22, true), // rlwinm. r26, r3, 13, 5, 22
        m_form(20, 4, 26, 7, 20, 8, true),  // rlwimi. r26, r4, 7, 20, 8 (wrapping mask)
        m_form(23, 3, 27, 4, 0, 31, true),  // rlwnm. r27, r3, r4, 0, 31
        // Compares, CR ops, SPRs
        x_form(31, 4, 3, 4, 0, false),    // cmpw cr1, r3, r4
        x_form(31, 8, 3, 4, 32, false),   // cmplw cr2, r3, r4
        d_form(11, 12, 3, -1),            // cmpwi cr3, r3, -1
        d_form(10, 16, 4, 0x1234),        // cmplwi cr4, r4, 0x1234
        x_form(19, 1, 4, 9, 257, false),  // crand 1, 4, 9
        x_form(19, 2, 5, 10, 449, false), // cror 2, 5, 10
        x_form(19, 3, 6, 11, 193, false), // crxor 3, 6, 11
        x_form(19, 20, 4, 0, 0, false),   // mcrf cr5, cr1
        mtspr(8, 5),                      // mtlr r5
        mfspr(28, 8),                     // mflr r28
        mtspr(9, 6),                      // mtctr r6
        mfspr(29, 9),                     // mfctr r29
        x_form(31, 30, 0, 0, 19, false),  // mfcr r30
        (31 << 26) | (28 << 21) | (0x5a << 12) | (144 << 1), // mtcrf 0x5a, r28
        x_form(31, 24, 0, 0, 512, false), // mcrxr cr6
        mtspr(1, 3),                      // mtxer r3
        mfspr(31, 1),                     // mfxer r31
        b_rel(0, false),                  // b .
    ];

    let test_pairs: &[(u32, u32, u32)] = &[
        (0x8000_0000, 0xffff_ffff, 0),           // INT_MIN / -1, neg overflow
        (0x8000_0000, 0, ppc::XER_CA),           // divide by zero (neg), sraw 0
        (0x7fff_ffff, 0, ppc::XER_SO),           // divide by zero (pos)
        (0x7fff_ffff, 1, 0),                     // signed add overflow
        (0xffff_ffff, 32, ppc::XER_CA),          // shift >= 32, negative sraw
        (0x8000_0001, 31, 0),                    // sraw sticky carry at shift 31
        (0x8000_0000, 31, ppc::XER_CA),          // sraw exact power of 2 -> no carry!
        (0x1234_5678, 0x9abc_def0, 0),           // general bits
        (0, 0, 0),                               // all zeros
        (0xffff_ff80, 0x0000_003f, ppc::XER_CA), // shift 63, extsb/extsh
    ];

    let mut jit_m = make_machine(&program, true, 1);
    let mut ref_m = make_machine(&program, false, 1);

    for (case_idx, &(a, b, xer)) in test_pairs.iter().enumerate() {
        for m in [&mut jit_m, &mut ref_m] {
            m.cpu.pc = CODE_EA;
            m.cpu.gpr[3] = a;
            m.cpu.gpr[4] = b;
            m.cpu.xer = xer;
            m.cpu.cr = 0x1357_9bdf;
        }
        let budget = program.len() as u64;
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("alu case {case_idx}"));
    }

    let stats = jit_m.jit_stats();
    assert!(stats.blocks_compiled >= 1);
    assert!(stats.instructions_compiled >= program.len() as u64);
    assert!(stats.instructions_executed >= (test_pairs.len() as u64 - 1) * program.len() as u64);
}

#[test]
fn jit_memory_loads_stores_updates_reverse_multiple_and_float_match_evaluator() {
    let program = [
        // r3 = DATA_EA, r4 = 0x1122_3344, r5 = 0x8001_f00d, r6 = 4
        d_form(36, 4, 3, 0), // stw r4, 0(r3)
        d_form(37, 5, 3, 4), // stwu r5, 4(r3) -> r3 = DATA_EA + 4
        d_form(44, 4, 3, 4), // sth r4, 4(r3)
        d_form(45, 5, 3, 6), // sthu r5, 6(r3) -> r3 = DATA_EA + 10
        d_form(38, 4, 3, 2), // stb r4, 2(r3)
        d_form(39, 5, 3, 3), // stbu r5, 3(r3) -> r3 = DATA_EA + 13
        // Indexed stores + reverse-endian stores
        d_form(14, 3, 0, 0),                                     // li r3, 0
        d_form(15, 3, 0, (DATA_EA >> 16) as i16),                // lis r3, DATA_EA>>16
        (24 << 26) | (3 << 21) | (3 << 16) | (DATA_EA & 0xffff), // ori r3, r3, DATA_EA&0xffff
        x_form(31, 4, 3, 6, 151, false),                         // stwx r4, r3, r6 (at +4)
        x_form(31, 5, 3, 6, 183, false), // stwux r5, r3, r6 (at +4, r3 += 4)
        x_form(31, 4, 3, 6, 662, false), // stwbrx r4, r3, r6 (at +8)
        x_form(31, 5, 3, 6, 918, false), // sthbrx r5, r3, r6 (at +8)
        // Loads: lwz, lwzu, lhz, lhzu, lha, lhau, lbz, lbzu, lwbrx, lhbrx
        d_form(32, 10, 3, -4),            // lwz r10, -4(r3)
        d_form(33, 11, 3, 4),             // lwzu r11, 4(r3) -> r3 = DATA_EA + 8
        d_form(40, 12, 3, 0),             // lhz r12, 0(r3)
        d_form(42, 13, 3, 0),             // lha r13, 0(r3) (sign-extends negative half!)
        d_form(43, 14, 3, 2),             // lhau r14, 2(r3) -> r3 = DATA_EA + 10
        d_form(34, 15, 3, 0),             // lbz r15, 0(r3)
        d_form(35, 16, 3, 1),             // lbzu r16, 1(r3) -> r3 = DATA_EA + 11
        x_form(31, 17, 3, 6, 534, false), // lwbrx r17, r3, r6
        x_form(31, 18, 3, 6, 790, false), // lhbrx r18, r3, r6
        // stmw / lmw (r28..r31)
        d_form(15, 7, 0, (DATA_EA >> 16) as i16),
        (24 << 26) | (7 << 21) | (7 << 16) | ((DATA_EA + 0x40) & 0xffff),
        d_form(47, 28, 7, 0), // stmw r28, 0(r7)
        d_form(14, 28, 0, 0), // li r28, 0
        d_form(14, 29, 0, 0), // li r29, 0
        d_form(46, 28, 7, 0), // lmw r28, 0(r7)
        // Floating-point loads & stores (stfd, lfd, stfs, lfs + update)
        d_form(54, 1, 7, 0x20), // stfd f1, 0x20(r7)
        d_form(50, 2, 7, 0x20), // lfd f2, 0x20(r7)
        d_form(53, 1, 7, 0x28), // stfsu f1, 0x28(r7)
        d_form(49, 3, 7, 0),    // lfsu f3, 0(r7)
        b_rel(0, false),        // b .
    ];

    let mut jit_m = make_machine(&program, true, 1);
    let mut ref_m = make_machine(&program, false, 1);

    for iter in 0..4u32 {
        for m in [&mut jit_m, &mut ref_m] {
            m.cpu.pc = CODE_EA;
            m.cpu.gpr[3] = DATA_EA;
            m.cpu.gpr[4] = 0x1122_3344u32.wrapping_add(iter * 0x101);
            m.cpu.gpr[5] = 0x8001_f00du32.wrapping_add(iter);
            m.cpu.gpr[6] = 4;
            m.cpu.gpr[28] = 0xaaaa_0001 + iter;
            m.cpu.gpr[29] = 0xbbbb_0002 + iter;
            m.cpu.gpr[30] = 0xcccc_0003 + iter;
            m.cpu.gpr[31] = 0xdddd_0004 + iter;
            m.cpu.fpr[1] = [1.5f64.to_bits(), 2.5f64.to_bits()];
            // Toggle HID2_PSE on odd iterations to check lfs ps1 duplication.
            m.cpu.spr[920] = if iter & 1 != 0 { ppc::HID2_PSE } else { 0 };
        }
        let budget = program.len() as u64;
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("memory iter {iter}"));
    }
    assert!(jit_m.jit_stats().instructions_executed >= 3 * program.len() as u64);
}

#[test]
fn jit_counted_loop_with_decrementer_interrupts_matches_evaluator() {
    // Hot loop running > 64 iterations so the default threshold (64) triggers compilation,
    // interrupted repeatedly by a Decrementer handler that rearms DEC and executes `rfi`.
    const PROGRAM: [u32; 9] = [
        d_form(14, 3, 0, 0),   // li r3, 0
        d_form(14, 4, 0, 300), // li r4, 300
        mtspr(9, 4),           // mtctr r4
        // loop (PC + 12):
        d_form(14, 3, 3, 7),            // addi r3, r3, 7
        x_form(31, 3, 5, 3, 316, true), // xor. r5, r3, r3 (0)
        d_form(14, 6, 6, 1),            // addi r6, r6, 1
        bc_rel(16, 0, -12, false),      // bdnz loop
        d_form(14, 8, 3, 1),            // addi r8, r3, 1
        b_rel(0, false),                // b .
    ];
    const HANDLER: [u32; 4] = [
        d_form(14, 7, 7, 1),  // addi r7, r7, 1
        d_form(14, 9, 0, 17), // li r9, 17
        mtspr(22, 9),         // mtdec r9
        0x4c00_0064,          // rfi
    ];

    let setup = |jit: bool| {
        let mut m = make_machine(&PROGRAM, jit, 64);
        let handler_bytes: Vec<u8> = HANDLER.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(0x900, &handler_bytes).unwrap();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_EE;
        m.cpu.spr[22] = 13;
        m
    };

    let mut jit_m = setup(true);
    let mut ref_m = setup(false);

    for budget in [1, 2, 3, 5, 7, 11, 40, 97, 350, 800, 2_000] {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("loop budget {budget}"));
    }

    assert_eq!(jit_m.cpu.gpr[3], 300 * 7);
    assert_eq!(jit_m.cpu.gpr[6], 300);
    assert_eq!(jit_m.cpu.gpr[8], 300 * 7 + 1);
    assert!(jit_m.cpu.gpr[7] > 5, "decrementer handler should have run");
    let stats = jit_m.jit_stats();
    assert!(stats.blocks_compiled > 0);
    assert!(stats.instructions_executed > 800);
}

#[test]
fn jit_mid_block_abort_on_mmio_and_dsi_matches_evaluator() {
    struct TestBus(u32);
    impl Bus for TestBus {
        fn read(&mut self, physical: u32, _width: u8) -> BusRead {
            if physical == 0x0c00_0000 {
                self.0 = self.0.wrapping_add(1);
                BusRead::Value(0x55aa_0000 | self.0)
            } else {
                BusRead::Unclaimed
            }
        }
        fn write(&mut self, physical: u32, _width: u8, value: u32) -> BusWrite {
            if physical == 0x0c00_0004 {
                self.0 = value;
                BusWrite::Handled
            } else {
                BusWrite::Unclaimed
            }
        }
    }

    // Block with normal ALU, then an MMIO load/store (via r3 = 0xcc00_0000), then ALU.
    // On a later iteration, r3 points to unmapped memory to test a mid-block DSI fault
    // with `lwzu` (verifying r3 is NOT updated on the faulting instruction!).
    let program = [
        d_form(14, 4, 4, 1), // addi r4, r4, 1
        d_form(33, 5, 3, 0), // lwzu r5, 0(r3)  -> MMIO or DSI abort!
        d_form(36, 5, 3, 4), // stw r5, 4(r3)   -> MMIO store abort!
        d_form(14, 6, 5, 2), // addi r6, r5, 2
        b_rel(0, false),     // b .
    ];

    let setup = |jit: bool| {
        let mut m = Machine::new(Config::new(Profile::GameCube), TestBus(10));
        m.map_boot_memory();
        // Map 0xcc00_0000 -> 0x0c00_0000 via DBAT2 for MMIO.
        m.cpu.spr[540] = 0xcc00_0003; // DBAT2U: 128 KiB, Vs=1, Vp=1
        m.cpu.spr[541] = 0x0c00_002a; // DBAT2L: WIMG=0101, PP=RW
        let bytes: Vec<u8> = program.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(CODE_PHYS, &bytes).unwrap();
        // Simple DSI handler at 0x300 that halts at 0x304 (`b .`).
        let dsi: [u32; 2] = [d_form(14, 20, 20, 1), b_rel(0, false)];
        let dsi_bytes: Vec<u8> = dsi.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(0x300, &dsi_bytes).unwrap();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR;
        if jit {
            m.set_jit(true);
            m.set_jit_threshold(1);
        }
        m
    };

    let mut jit_m = setup(true);
    let mut ref_m = setup(false);

    // Iteration 0 warms and compiles; iterations 1..3 run in JIT and abort mid-block on MMIO.
    for iter in 0..4 {
        for m in [&mut jit_m, &mut ref_m] {
            m.cpu.pc = CODE_EA;
            m.cpu.gpr[3] = 0xcc00_0000;
        }
        assert_eq!(jit_m.run(5), Stop::Budget);
        assert_eq!(ref_m.run(5), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("mmio iter {iter}"));
    }
    assert!(jit_m.jit_stats().fallbacks >= 2);

    // Now point r3 at unmapped memory (0x4000_0000) to trigger a mid-block DSI fault on `lwzu`.
    for m in [&mut jit_m, &mut ref_m] {
        m.cpu.pc = CODE_EA;
        m.cpu.gpr[3] = 0x4000_0000;
    }
    assert_eq!(jit_m.run(4), Stop::Budget);
    assert_eq!(ref_m.run(4), Stop::Budget);
    assert_same_state(&jit_m, &ref_m, "mid-block dsi fault");
    assert_eq!(jit_m.cpu.gpr[3], 0x4000_0000);
    assert_eq!(jit_m.cpu.gpr[20], 1);
}

#[test]
fn jit_observes_aliased_icbi_and_hid0_icfi_invalidation() {
    const ALIAS_EA: u32 = 0xc000_4000;
    let initial = [
        d_form(14, 3, 0, 1), // li r3, 1
        b_rel(0, false),     // b .
    ];
    let mut jit_m = make_machine(&initial, true, 2);
    let mut ref_m = make_machine(&initial, false, 2);

    let step = |m: &mut Machine| {
        m.cpu.pc = CODE_EA;
        assert_eq!(m.run(2), Stop::Budget);
        m.cpu.gpr[3]
    };

    // Runs 1-2 warm & compile (threshold=2); run 3 executes in JIT.
    for _ in 0..3 {
        assert_eq!(step(&mut jit_m), 1);
        assert_eq!(step(&mut ref_m), 1);
    }
    let compiled_initial = jit_m.jit_stats().blocks_compiled;
    assert!(compiled_initial >= 1);
    assert!(jit_m.jit_stats().instructions_executed >= 2);

    // Overwrite guest code via uncached alias WITHOUT `icbi`: both JIT and evaluator must keep 1.
    let patched1 = d_form(14, 3, 0, 2); // li r3, 2
    jit_m
        .compiled_store::<4>(ALIAS_EA, u64::from(patched1))
        .unwrap();
    ref_m
        .compiled_store::<4>(ALIAS_EA, u64::from(patched1))
        .unwrap();
    assert_eq!(step(&mut jit_m), 1);
    assert_eq!(step(&mut ref_m), 1);

    // Now issue `icbi` on the aliased address: JIT must invalidate and observe 2!
    jit_m.invalidate(ALIAS_EA).unwrap();
    ref_m.invalidate(ALIAS_EA).unwrap();
    let inv_after_icbi = jit_m.jit_stats().invalidations;
    assert_eq!(inv_after_icbi, compiled_initial);
    for _ in 0..3 {
        assert_eq!(step(&mut jit_m), 2);
        assert_eq!(step(&mut ref_m), 2);
    }
    let compiled_after_icbi = jit_m.jit_stats().blocks_compiled;
    assert!(compiled_after_icbi > compiled_initial);

    // Overwrite again and flush all via `HID0[ICFI]` (spr 1008, bit 11 = 0x800).
    let patched2 = d_form(14, 3, 0, 3); // li r3, 3
    jit_m
        .compiled_store::<4>(ALIAS_EA, u64::from(patched2))
        .unwrap();
    ref_m
        .compiled_store::<4>(ALIAS_EA, u64::from(patched2))
        .unwrap();
    jit_m.write_spr(1008, 0x800).unwrap();
    ref_m.write_spr(1008, 0x800).unwrap();
    assert_eq!(jit_m.jit_stats().invalidations, compiled_after_icbi);
    for _ in 0..3 {
        assert_eq!(step(&mut jit_m), 3);
        assert_eq!(step(&mut ref_m), 3);
    }
    assert_same_state(&jit_m, &ref_m, "after icbi and icfi");
}

#[test]
fn jit_random_instruction_sequences_match_evaluator() {
    // Deterministic xorshift64 PRNG so test failures are 100% reproducible.
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as u32
    };

    for trial in 0..80 {
        let mut program = Vec::with_capacity(28);
        // Reserve r10 = DATA_EA as a valid MEM1 base pointer for loads/stores.
        program.push(d_form(15, 10, 0, (DATA_EA >> 16) as i16));
        program.push((24 << 26) | (10 << 21) | (10 << 16) | (DATA_EA & 0xffff));

        // Generate 22 random supported instructions over r3..r9 (leaving r10 intact).
        for _ in 0..22 {
            let rd = 3 + (next() % 7);
            let ra = 3 + (next() % 7);
            let rb = 3 + (next() % 7);
            let rc = (next() & 1) != 0;
            let oe = (next() & 1) != 0;
            let imm = (next() & 0xffff) as i16;
            let word = match next() % 28 {
                0 => d_form(14, rd, ra, imm),             // addi
                1 => d_form(15, rd, ra, imm),             // addis
                2 => d_form(12, rd, ra, imm),             // addic
                3 => d_form(13, rd, ra, imm),             // addic.
                4 => d_form(8, rd, ra, imm),              // subfic
                5 => d_form(7, rd, ra, imm),              // mulli
                6 => xo_form(rd, ra, rb, oe, 266, rc),    // add[o][.]
                7 => xo_form(rd, ra, rb, oe, 10, rc),     // addc[o][.]
                8 => xo_form(rd, ra, rb, oe, 138, rc),    // adde[o][.]
                9 => xo_form(rd, ra, rb, oe, 40, rc),     // subf[o][.]
                10 => xo_form(rd, ra, rb, oe, 8, rc),     // subfc[o][.]
                11 => xo_form(rd, ra, rb, oe, 136, rc),   // subfe[o][.]
                12 => xo_form(rd, ra, 0, oe, 104, rc),    // neg[o][.]
                13 => xo_form(rd, ra, rb, oe, 235, rc),   // mullw[o][.]
                14 => xo_form(rd, ra, rb, false, 75, rc), // mulhw[.]
                15 => xo_form(rd, ra, rb, false, 11, rc), // mulhwu[.]
                16 => xo_form(rd, ra, rb, oe, 491, rc),   // divw[o][.]
                17 => xo_form(rd, ra, rb, oe, 459, rc),   // divwu[o][.]
                18 => x_form(31, ra, rd, rb, 28, rc),     // and[.]
                19 => x_form(31, ra, rd, rb, 444, rc),    // or[.]
                20 => x_form(31, ra, rd, rb, 316, rc),    // xor[.]
                21 => x_form(31, ra, rd, rb, 24, rc),     // slw[.]
                22 => x_form(31, ra, rd, rb, 536, rc),    // srw[.]
                23 => x_form(31, ra, rd, rb, 792, rc),    // sraw[.]
                24 => m_form(21, ra, rd, next() & 31, next() & 31, next() & 31, rc), // rlwinm[.]
                25 => x_form(
                    31,
                    (next() & 7) << 2,
                    ra,
                    rb,
                    if next() & 1 == 0 { 0 } else { 32 },
                    false,
                ), // cmpw / cmplw
                26 => {
                    let off = ((next() & 0x3c) as i16) & !3;
                    if next() & 1 == 0 {
                        d_form(36, rd, 10, off) // stw
                    } else {
                        d_form(32, rd, 10, off) // lwz
                    }
                }
                _ => {
                    let off = (next() & 0x3e) as i16;
                    match next() % 4 {
                        0 => d_form(44, rd, 10, off), // sth
                        1 => d_form(40, rd, 10, off), // lhz
                        2 => d_form(42, rd, 10, off), // lha
                        _ => d_form(34, rd, 10, off), // lbz
                    }
                }
            };
            program.push(word);
        }
        // Conditional branch based on CR0[LT] skipping 1 instruction, then `b .`.
        program.push(bc_rel(12, 0, 8, false)); // blt +8
        program.push(d_form(14, 3, 3, 1)); // addi r3, r3, 1
        program.push(b_rel(0, false)); // b .

        let mut jit_m = make_machine(&program, true, 1);
        let mut ref_m = make_machine(&program, false, 1);

        // Seed registers and scratch RAM identically.
        let mut init_regs = [0u32; 10];
        for r in &mut init_regs {
            *r = next();
        }
        let mut init_ram = [0u8; 64];
        for chunk in init_ram.as_chunks_mut::<4>().0 {
            *chunk = next().to_be_bytes();
        }
        let init_xer = (next() & 7) << 29;
        let init_cr = next();
        for m in [&mut jit_m, &mut ref_m] {
            m.write_physical(DATA_PHYS, &init_ram).unwrap();
            for (i, &val) in init_regs.iter().enumerate() {
                m.cpu.gpr[i] = val;
            }
            m.cpu.xer = init_xer;
            m.cpu.cr = init_cr;
        }

        // Warm all cache lines and compile, then run two more passes in JIT code!
        for pass in 0..3 {
            for m in [&mut jit_m, &mut ref_m] {
                m.cpu.pc = CODE_EA;
            }
            let budget = program.len() as u64 + 2;
            assert_eq!(jit_m.run(budget), Stop::Budget);
            assert_eq!(ref_m.run(budget), Stop::Budget);
            assert_same_state(&jit_m, &ref_m, &format!("random trial {trial} pass {pass}"));
        }
        assert!(jit_m.jit_stats().instructions_executed >= program.len() as u64);
    }
}

#[test]
fn jit_diagnostics_track_dispatch_admission_hot_table_memory_eval_and_perf_map() {
    // Two blocks: block A (3 insns: lwz, stw, b +8) -> block B (2 insns: addi, b -12)
    let program = [
        d_form(32, 4, 3, 0), // 0: lwz r4, 0(r3)
        d_form(36, 4, 3, 4), // 4: stw r4, 4(r3)
        b_rel(8, false),     // 8: b +8 (to offset 16)
        0x6000_0000,         // 12: nop (skipped)
        d_form(14, 5, 5, 1), // 16: addi r5, r5, 1
        b_rel(-20, false),   // 20: b -20 (back to offset 0)
    ];

    let mut m = make_machine(&program, true, 1);
    let map_dir = std::env::var_os("TMPDIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let map_path = map_dir.join(format!("alchemii-jit-test-perf-{}.map", std::process::id()));
    let _ = std::fs::remove_file(&map_path);
    m.set_jit_perf_map_path(map_path.clone());

    m.cpu.gpr[3] = DATA_EA;
    // Run 30 cycles: warms & compiles both blocks, runs several linked iterations,
    // and hits a deadline admission failure on the final partial block.
    assert_eq!(m.run(30), Stop::Budget);

    let stats = m.jit_stats();
    assert!(stats.blocks_compiled >= 2);
    assert!(stats.run_jit_entries >= 1);
    assert!(stats.block_invocations >= 4);
    assert!(stats.successor_hits >= 3);
    assert!(stats.mean_dynamic_block_len() > 1.5);
    assert!(stats.outer_probe_misses >= 2);
    assert!(stats.mem_load_direct >= 2);
    assert!(stats.mem_store_direct >= 2);
    assert_eq!(stats.mem_load_abort, 0);
    assert_eq!(stats.mem_store_abort, 0);
    assert!(stats.eval_ops[crate::jit::EvalOpKind::MemScalar as usize] >= 2);
    assert!(stats.compile_stop_branch >= 2);

    // Check perf map was written with two symbol lines.
    let map_text = std::fs::read_to_string(&map_path).unwrap();
    let _ = std::fs::remove_file(&map_path);
    assert!(
        map_text.lines().count() >= 2 && map_text.contains("jit_block_80004000_"),
        "unexpected perf map contents: {map_text}"
    );

    // Trigger an explicit deadline admission failure: block A has len 3, budget 2.
    m.cpu.pc = CODE_EA;
    let before_deadline = m.jit_stats().admit_fail_deadline;
    assert_eq!(m.run(2), Stop::Budget);
    assert!(m.jit_stats().admit_fail_deadline > before_deadline);

    // Trigger an UNCOMPILABLE start with `mfdec` (Special::Spr(22), J2-ineligible)
    // and verify hot_collisions/warmup_losses by colliding two PCs `4096 * 4` bytes apart.
    let uncomp_phys = 0x9000u32;
    let uncomp_ea = 0x8000_9000u32;
    let uncomp_prog = [mfspr(3, 22), b_rel(-4, false)];
    let uncomp_bytes: Vec<u8> = uncomp_prog.iter().flat_map(|w| w.to_be_bytes()).collect();
    m.write_physical(uncomp_phys, &uncomp_bytes).unwrap();
    m.cpu.pc = uncomp_ea;
    assert_eq!(m.run(6), Stop::Budget);
    let stats2 = m.jit_stats();
    assert!(stats2.uncompilable_starts >= 1);
    assert!(stats2.uncompilable_hits >= 1);
    assert!(stats2.eval_ops[crate::jit::EvalOpKind::SpecialDec as usize] >= 3);

    // Hot-table collision test: one more start than a set has ways evicts the coldest.
    let set = super::Jit::hot_set(CODE_EA);
    let starts: Vec<u32> = (0..0x10_0000)
        .map(|word| CODE_EA + word * 4)
        .filter(|&ea| super::Jit::hot_set(ea) == set)
        .take(super::HOT_WAYS + 1)
        .collect();
    let mut m_col = make_machine(&[d_form(14, 3, 3, 1), b_rel(0, false)], true, 10);
    for &ea in &starts {
        assert_eq!(m_col.jit_stats().hot_collisions, 0);
        m_col
            .write_physical(ea - CODE_EA + CODE_PHYS, &d_form(14, 3, 3, 1).to_be_bytes())
            .unwrap();
        m_col.cpu.pc = ea;
        assert_eq!(m_col.run(1), Stop::Budget);
    }
    let col_stats = m_col.jit_stats();
    assert_eq!(col_stats.hot_collisions, 1);
    assert_eq!(col_stats.hot_warmup_losses, 1);
}

#[test]
fn jit_retires_shared_page_blocks_when_rx_mprotect_fails() {
    // Block A at CODE_EA; Block B at CODE_EA + 0x100. Both compile onto the same host RX page.
    let block_a = [d_form(14, 3, 3, 5), b_rel(0, false)]; // addi r3, r3, 5; b .
    let block_b = [d_form(14, 4, 4, 7), b_rel(0, false)]; // addi r4, r4, 7; b .
    let mut jit_m = make_machine(&block_a, true, 1);
    let mut ref_m = make_machine(&block_a, false, 1);
    let b_bytes: Vec<u8> = block_b.iter().flat_map(|w| w.to_be_bytes()).collect();
    jit_m.write_physical(CODE_PHYS + 0x100, &b_bytes).unwrap();
    ref_m.write_physical(CODE_PHYS + 0x100, &b_bytes).unwrap();

    // Compile and execute block A so it is cached on page 0.
    for _ in 0..3 {
        jit_m.cpu.pc = CODE_EA;
        ref_m.cpu.pc = CODE_EA;
        assert_eq!(jit_m.run(2), Stop::Budget);
        assert_eq!(ref_m.run(2), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, "before rx failure");
    }
    assert!(jit_m.jit_stats().blocks_compiled >= 1);
    let epoch_before = jit_m.jit_code_epoch();

    // Inject an RW->RX failure when compiling block B on the same page.
    jit_m.jit_fail_next_rx_mprotect();
    jit_m.cpu.pc = CODE_EA + 0x100;
    ref_m.cpu.pc = CODE_EA + 0x100;
    assert_eq!(jit_m.run(2), Stop::Budget);
    assert_eq!(ref_m.run(2), Stop::Budget);
    assert_same_state(&jit_m, &ref_m, "during rx failure");

    let stats_after_fail = jit_m.jit_stats();
    assert_eq!(stats_after_fail.protect_failures, 1);
    assert!(stats_after_fail.invalidations >= 1);
    assert!(jit_m.jit_code_epoch() > epoch_before);

    // Block A must have been retired (not executed on an RW page), then cleanly recompiled
    // on a fresh RX chunk.
    for pass in 0..3 {
        jit_m.cpu.pc = CODE_EA;
        ref_m.cpu.pc = CODE_EA;
        assert_eq!(jit_m.run(2), Stop::Budget);
        assert_eq!(ref_m.run(2), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("after rx recovery pass {pass}"));
    }
    assert!(jit_m.jit_stats().blocks_compiled > stats_after_fail.blocks_compiled);
}

#[test]
fn jit_linked_loops_exact_across_every_budget_remainder_and_decrementer() {
    // Two-block loop (period = 7 insns: block A = 3 insns, block B = 4 insns) with a
    // decrementer handler at 0x900 that increments r10, rearms DEC, and executes `rfi`.
    const PROGRAM: [u32; 8] = [
        // Block A (offset 0, 3 insns -> jumps to offset 16):
        d_form(14, 3, 3, 3), // addi r3, r3, 3
        d_form(14, 4, 4, 1), // addi r4, r4, 1
        b_rel(8, false),     // b +8 -> offset 16
        0x6000_0000,         // nop (unused gap)
        // Block B (offset 16, 4 insns -> backward branch to offset 0):
        d_form(14, 5, 5, 5),       // addi r5, r5, 5
        d_form(14, 6, 3, 2),       // addi r6, r3, 2
        d_form(14, 7, 7, 1),       // addi r7, r7, 1
        bc_rel(16, 0, -28, false), // bdnz offset 0 (28 - 28 = 0)
    ];
    const HANDLER: [u32; 4] = [
        d_form(14, 10, 10, 1), // addi r10, r10, 1
        d_form(14, 11, 0, 19), // li r11, 19
        mtspr(22, 11),         // mtdec r11
        0x4c00_0064,           // rfi
    ];

    let setup = |jit: bool, init_dec: u32| {
        let mut m = make_machine(&PROGRAM, jit, 1);
        let handler_bytes: Vec<u8> = HANDLER.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(0x900, &handler_bytes).unwrap();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_EE;
        m.cpu.spr[22] = init_dec;
        m.cpu.ctr = 10_000;
        m
    };

    // Test across multiple initial decrementer phases and every small budget remainder 1..=25.
    for init_dec in [5u32, 7, 11, 13, 19] {
        let mut jit_m = setup(true, init_dec);
        let mut ref_m = setup(false, init_dec);

        // Warm & link both blocks first, then step through every budget remainder 1..=25 plus a
        // large 2500-cycle slice that crosses the 2048-instruction interval and multiple DEC IRQs.
        for budget in [14u64, 50, 2500]
            .into_iter()
            .chain(1u64..=25)
            .chain([31, 63, 127])
        {
            assert_eq!(jit_m.run(budget), Stop::Budget);
            assert_eq!(ref_m.run(budget), Stop::Budget);
            assert_same_state(
                &jit_m,
                &ref_m,
                &format!("linked loop dec={init_dec} budget={budget}"),
            );
        }
        let stats = jit_m.jit_stats();
        // Block A runs on through its forward branch into B, so only the loop itself links.
        assert!(stats.links_patched >= 1, "expected the loop to link");
        assert!(
            stats.native_link_hits > 200,
            "expected native link chain hits, got {}",
            stats.native_link_hits
        );
        assert!(stats.outer_probe_filtered > 0);
        assert!(jit_m.cpu.gpr[10] > 5, "decrementer should have fired");
    }
}

#[test]
fn jit_differential_abort_at_every_instruction_position() {
    struct MmioBus;
    impl Bus for MmioBus {
        fn read(&mut self, physical: u32, _width: u8) -> BusRead {
            if physical == 0x0c00_0000 {
                BusRead::Value(0x1234_5678)
            } else {
                BusRead::Unclaimed
            }
        }
        fn write(&mut self, physical: u32, _width: u8, _value: u32) -> BusWrite {
            if physical == 0x0c00_0004 {
                BusWrite::Handled
            } else {
                BusWrite::Unclaimed
            }
        }
    }

    // Block A (offset 0, 2 insns): addi r3, r3, 1; b +8 -> Block B (offset 12, 6 insns).
    // Block B has memory ops at indices 0, 1, 2, 3, 4 (via r10..r14) followed by `b -28`.
    // By pointing exactly one of r10..r14 at MMIO (0xcc00_0000 / +4) while the others point
    // at DATA_EA, we force a mid-block abort at every single position 0..5 inside a linked chain!
    const PROGRAM: [u32; 9] = [
        // Block A (offset 0):
        d_form(14, 3, 3, 1), // 0: addi r3, r3, 1
        b_rel(8, false),     // 4: b +8 -> offset 12
        0x6000_0000,         // 8: nop (gap)
        // Block B (offset 12):
        d_form(32, 20, 10, 0), // idx 0: lwz r20, 0(r10)
        d_form(36, 20, 11, 4), // idx 1: stw r20, 4(r11)
        d_form(33, 21, 12, 0), // idx 2: lwzu r21, 0(r12)
        d_form(37, 21, 13, 4), // idx 3: stwu r21, 4(r13)
        d_form(32, 22, 14, 0), // idx 4: lwz r22, 0(r14)
        b_rel(-32, false),     // idx 5: b offset 0 (32 - 32 = 0)
    ];

    let setup = |jit: bool| {
        let mut m = Machine::new(Config::new(Profile::GameCube), MmioBus);
        m.map_boot_memory();
        m.cpu.spr[540] = 0xcc00_0003; // DBAT2U: 128 KiB MMIO
        m.cpu.spr[541] = 0x0c00_002a; // DBAT2L: WIMG=0101, PP=RW
        let bytes: Vec<u8> = PROGRAM.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(CODE_PHYS, &bytes).unwrap();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR;
        if jit {
            m.set_jit(true);
            m.set_jit_threshold(1);
        }
        m
    };

    let mut jit_m = setup(true);
    let mut ref_m = setup(false);

    // First run cleanly on RAM so Block A and Block B compile and link natively (A <-> B).
    for m in [&mut jit_m, &mut ref_m] {
        m.cpu.pc = CODE_EA;
        for (index, value) in m.cpu.gpr[10..=14].iter_mut().enumerate() {
            *value = DATA_EA + index as u32 * 16;
        }
    }
    assert_eq!(jit_m.run(40), Stop::Budget);
    assert_eq!(ref_m.run(40), Stop::Budget);
    assert_same_state(&jit_m, &ref_m, "abort setup clean linked run");
    assert!(jit_m.jit_stats().links_patched >= 2);
    assert!(jit_m.jit_stats().native_link_hits > 0);

    // Now trigger mid-block abort at every position 0, 1, 2, 3, 4 (entered via linked A -> B!).
    for abort_pos in 0..5usize {
        for m in [&mut jit_m, &mut ref_m] {
            m.cpu.pc = CODE_EA;
            for r in 0..5usize {
                m.cpu.gpr[10 + r] = if r == abort_pos {
                    0xcc00_0000
                } else {
                    DATA_EA + (r as u32) * 16
                };
            }
        }
        assert_eq!(jit_m.run(12), Stop::Budget);
        assert_eq!(ref_m.run(12), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("abort position {abort_pos}"));
    }
    let stats = jit_m.jit_stats();
    assert!(stats.mem_load_abort >= 3);
    assert!(stats.mem_store_abort >= 2);
}

#[test]
fn jit_invalidation_of_linked_successor_unlinks_and_recompiles() {
    // Place Block A on cache line 0 (CODE_PHYS + 0x00) and Block B on cache line 2
    // (CODE_PHYS + 0x40) so `icbi` on Block B leaves Block A alive and forces unlinking!
    let block_a = [
        d_form(14, 3, 3, 1), // addi r3, r3, 1
        b_rel(0x3c, false),  // b +0x3c -> CODE_EA + 0x40
    ];
    let block_b_v1 = [
        d_form(14, 4, 4, 10), // addi r4, r4, 10
        b_rel(-0x44, false),  // b CODE_EA
    ];
    let block_b_v2 = [
        d_form(14, 4, 4, 100), // addi r4, r4, 100
        b_rel(-0x44, false),   // b CODE_EA
    ];

    let setup = |jit: bool| {
        let mut m = make_machine(&block_a, jit, 1);
        let b_bytes: Vec<u8> = block_b_v1.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(CODE_PHYS + 0x40, &b_bytes).unwrap();
        m
    };

    let mut jit_m = setup(true);
    let mut ref_m = setup(false);

    // Run enough cycles to compile and natively link A -> B and B -> A.
    assert_eq!(jit_m.run(40), Stop::Budget);
    assert_eq!(ref_m.run(40), Stop::Budget);
    assert_same_state(&jit_m, &ref_m, "linked v1");
    let stats_v1 = jit_m.jit_stats();
    assert!(stats_v1.links_patched >= 2);
    assert!(stats_v1.native_link_hits > 0);

    // Patch ONLY Block B and issue `icbi` on Block B's cache line.
    for m in [&mut jit_m, &mut ref_m] {
        m.compiled_store::<4>(CODE_EA + 0x40, u64::from(block_b_v2[0]))
            .unwrap();
        m.invalidate(CODE_EA + 0x40).unwrap();
    }
    let stats_after_icbi = jit_m.jit_stats();
    assert!(
        stats_after_icbi.link_unlinks >= 1,
        "expected A->B link to be unlinked on B's icbi"
    );

    // Continuing from Block A must NOT jump into stale B_v1; it must observe +100 and re-link.
    assert_eq!(jit_m.run(40), Stop::Budget);
    assert_eq!(ref_m.run(40), Stop::Budget);
    assert_same_state(&jit_m, &ref_m, "after linked successor icbi");
    assert!(jit_m.jit_stats().links_patched > stats_after_icbi.links_patched);
}

#[test]
fn jit_buffer_reuse_after_full_invalidation_executes_fresh_code() {
    let prog_v1 = [
        d_form(14, 3, 3, 1), // addi r3, r3, 1
        d_form(14, 4, 4, 2), // addi r4, r4, 2
        b_rel(-8, false),    // self-loop to offset 0
    ];
    let prog_v2 = [
        d_form(14, 3, 3, 11), // addi r3, r3, 11
        d_form(14, 4, 4, 29), // addi r4, r4, 29
        b_rel(-8, false),     // self-loop to offset 0
    ];

    let mut jit_m = make_machine(&prog_v1, true, 1);
    let mut ref_m = make_machine(&prog_v1, false, 1);

    // Compile and natively self-link prog_v1.
    assert_eq!(jit_m.run(45), Stop::Budget);
    assert_eq!(ref_m.run(45), Stop::Budget);
    assert_same_state(&jit_m, &ref_m, "buffer reuse v1");
    let v1_links = jit_m.jit_stats().native_link_hits;
    assert!(v1_links > 5);

    // Overwrite program and issue `HID0[ICFI]` (`invalidate_all` -> resets CodeBuffer for reuse).
    for m in [&mut jit_m, &mut ref_m] {
        for (i, &w) in prog_v2.iter().enumerate() {
            m.compiled_store::<4>(CODE_EA + (i as u32) * 4, u64::from(w))
                .unwrap();
        }
        m.write_spr(1008, 0x800).unwrap();
        m.cpu.pc = CODE_EA;
    }

    assert_eq!(jit_m.run(45), Stop::Budget);
    assert_eq!(ref_m.run(45), Stop::Budget);
    assert_same_state(&jit_m, &ref_m, "buffer reuse v2");
    assert!(jit_m.jit_stats().native_link_hits > v1_links + 5);
}

#[test]
fn jit_inline_dsp_dirty_stores_match_helper_including_page_crossings() {
    // Exercise 1/2/4-byte ordinary, reverse, and update stores across distinct 4 KiB pages,
    // including unaligned stores straddling 4 KiB boundaries (0x0ffe, 0x0fff, 0x1ffd, 0x2fff)
    // and the very end of MEM1 (0x017f_fffc), verifying exact Dirty bitmap parity.
    let program = [
        // r3 = 0x8001_0000 (page 16), r4 = 0x1122_3344, r5 = 0x0ffd
        d_form(38, 4, 3, 0),      // stb r4, 0(r3)         -> page 16
        d_form(44, 4, 3, 0x0ffe), // sth r4, 0x0ffe(r3)    -> page 16 only (bytes ffe..fff)
        d_form(44, 4, 3, 0x0fff), // sth r4, 0x0fff(r3)    -> crosses pages 16 & 17!
        d_form(36, 4, 3, 0x2ffd), // stw r4, 0x2ffd(r3)    -> crosses pages 18 & 19!
        d_form(37, 4, 3, 0x4ffe), // stwu r4, 0x4ffe(r3)   -> crosses pages 20 & 21, updates r3!
        d_form(39, 4, 3, 0x1002), // stbu r4, 0x1002(r3)   -> page 22, updates r3!
        // r6 = 0x817f_fff0 (near end of MEM1, page 6143 = word 95 bit 63)
        d_form(36, 4, 6, 0x0c), // stw r4, 0x0c(r6)      -> 0x017f_fffc (last 4 bytes of MEM1)
        x_form(31, 4, 6, 7, 662, false), // stwbrx r4, r6, r7     -> reverse word store
        x_form(31, 4, 6, 7, 918, false), // sthbrx r4, r6, r7     -> reverse half store
        b_rel(0, false),        // b .
    ];

    let mut jit_m = make_machine(&program, true, 1);
    let mut ref_m = make_machine(&program, false, 1);
    jit_m.enable_test_dsp_dirty();
    ref_m.enable_test_dsp_dirty();

    for iter in 0..3u32 {
        for m in [&mut jit_m, &mut ref_m] {
            m.cpu.pc = CODE_EA;
            m.cpu.gpr[3] = 0x8001_0000 + iter * 0x10_0000;
            m.cpu.gpr[4] = 0x1122_3344u32.wrapping_add(iter);
            m.cpu.gpr[6] = 0x817f_fff0;
            m.cpu.gpr[7] = 4;
        }
        let budget = program.len() as u64;
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("dsp_dirty iter {iter}"));
        assert_eq!(
            jit_m.test_dsp_dirty_mem1_words(),
            ref_m.test_dsp_dirty_mem1_words(),
            "dsp_dirty bitmap mismatch on iter {iter}"
        );
    }

    let stats = jit_m.jit_stats();
    // 2 JIT passes * 9 scalar stores = 18 inline DSP-tracked stores, 0 slow helper stores!
    assert_eq!(stats.mem_store_slow_ok, 0);
    assert!(
        stats.mem_store_dsp_dirty_inline >= 18,
        "expected >= 18 inline DSP dirty stores, got {}",
        stats.mem_store_dsp_dirty_inline
    );
}

#[test]
fn jit_compare_branch_fusion_gpr_forwarding_and_dead_cr_match_evaluator() {
    // Test all 12 signed & unsigned compare+branch conditions (blt/bge/bgt/ble/beq/bne for
    // cmpw, cmplw, cmpwi with positive & negative imm, cmplwi, and record-form addi./or.),
    // plus >8 distinct GPRs forcing LRU eviction + dirty flush on mid-block abort and exit,
    // plus dead intra-block CR overwrite.
    let edge_vals: &[u32] = &[
        0,
        1,
        2,
        0x7fff_ffff,
        0x8000_0000,
        0xffff_fffe,
        0xffff_ffff,
        0x7fff_f000,
        0xffff_f000,
    ];

    // 1. Signed & unsigned compare + branch fusion across all 6 conditions and both polarities,
    //    verifying BOTH branch direction AND architectural CR value at exit!
    for &(signed, cmp_op) in &[(true, 0u32), (false, 32u32)] {
        for &(bo, bi) in &[
            (12u32, 0u32), // blt
            (4, 0),        // bge
            (12, 1),       // bgt
            (4, 1),        // ble
            (12, 2),       // beq
            (4, 2),        // bne
        ] {
            let program = [
                // Dead CR0 write (immediately overwritten by cmpw cr0, r3, r4 below!)
                x_form(31, 3, 5, 4, 444, true), // or. r5, r3, r4 (CR0 dead!)
                x_form(31, 0, 3, 4, cmp_op, false), // cmpw/cmplw cr0, r3, r4
                d_form(14, 6, 3, -1),           // addi r6, r3, -1 (preserves NZCV!)
                bc_rel(bo, bi, 8, false),       // bc +8 -> offset 20
                d_form(14, 7, 0, 11),           // not taken: li r7, 11
                b_rel(0, false),                // b .
                d_form(14, 7, 0, 22),           // taken: li r7, 22
                b_rel(0, false),                // b .
            ];
            let mut jit_m = make_machine(&program, true, 1);
            let mut ref_m = make_machine(&program, false, 1);

            for &a in edge_vals {
                for &b in edge_vals {
                    for m in [&mut jit_m, &mut ref_m] {
                        m.cpu.pc = CODE_EA;
                        m.cpu.gpr[3] = a;
                        m.cpu.gpr[4] = b;
                        m.cpu.gpr[7] = 0;
                        m.cpu.cr = 0xa5a5_a5a5;
                        m.cpu.xer = if (a ^ b) & 1 != 0 { ppc::XER_SO } else { 0 };
                    }
                    assert_eq!(jit_m.run(6), Stop::Budget);
                    assert_eq!(ref_m.run(6), Stop::Budget);
                    assert_same_state(
                        &jit_m,
                        &ref_m,
                        &format!("fusion signed={signed} bo={bo} bi={bi} a={a:#x} b={b:#x}"),
                    );
                }
            }
            let stats = jit_m.jit_stats();
            assert!(stats.fused_branches >= 1, "expected fused branch");
            assert!(stats.dead_cr_elided >= 1, "expected dead CR0 elision");
        }
    }

    // 2. Negative immediate compare (`cmpwi r3, -1` / `cmpwi r3, -100` using `cmn32_imm`) +
    //    >8 GPR LRU cache eviction + variable shift (`slw` followed by `srw` verifying upper 32
    //    bits stay zero in cached host regs!).
    let program2 = [
        d_form(14, 10, 3, -4),             // addi r10, r3, -4
        d_form(14, 11, 10, 8),             // addi r11, r10, 8
        d_form(14, 12, 11, -12),           // addi r12, r11, -12
        d_form(14, 13, 12, 16),            // addi r13, r12, 16
        d_form(14, 14, 13, -20),           // addi r14, r13, -20
        d_form(14, 15, 14, 24),            // addi r15, r14, 24
        d_form(14, 16, 15, -28),           // addi r16, r15, -28
        d_form(14, 17, 16, 32),            // addi r17, r16, 32
        d_form(14, 18, 17, -36),           // addi r18, r17, -36 (forces LRU spill!)
        d_form(14, 19, 10, 1),             // addi r19, r10, 1 (reloads spilled r10!)
        x_form(31, 3, 20, 4, 24, false),   // slw r20, r3, r4 (upper 32 bits must stay 0!)
        x_form(31, 20, 21, 4, 536, false), // srw r21, r20, r4
        x_form(31, 3, 22, 4, 792, false),  // sraw r22, r3, r4
        x_form(31, 22, 23, 4, 536, false), // srw r23, r22, r4
        d_form(11, 0, 3, -1),              // cmpwi cr0, r3, -1 (uses cmn32_imm)
        bc_rel(12, 0, 8, false),           // blt +8
        d_form(14, 24, 0, 1),
        b_rel(0, false),
        d_form(14, 24, 0, 2),
        b_rel(0, false),
    ];
    let mut jit_m = make_machine(&program2, true, 1);
    let mut ref_m = make_machine(&program2, false, 1);
    for &a in edge_vals {
        for shift in [0u32, 1, 4, 15, 31, 32, 40] {
            for m in [&mut jit_m, &mut ref_m] {
                m.cpu.pc = CODE_EA;
                m.cpu.gpr[3] = a;
                m.cpu.gpr[4] = shift;
                m.cpu.gpr[24] = 0;
            }
            assert_eq!(jit_m.run(20), Stop::Budget);
            assert_eq!(ref_m.run(20), Stop::Budget);
            assert_same_state(
                &jit_m,
                &ref_m,
                &format!("gpr cache + cmn + shifts a={a:#x} shift={shift}"),
            );
        }
    }
}

#[test]
fn jit_float_psq_cache_mfmsr_gqr_and_tb_match_evaluator() {
    fn a_form(op: u32, frd: u32, fra: u32, frb: u32, frc: u32, xo: u32, rc: bool) -> u32 {
        (op << 26)
            | (frd << 21)
            | (fra << 16)
            | (frb << 11)
            | (frc << 6)
            | (xo << 1)
            | u32::from(rc)
    }
    fn psq_form(op: u32, fr: u32, ra: u32, w: u32, i: u32, d: i16) -> u32 {
        (op << 26) | (fr << 21) | (ra << 16) | (w << 15) | (i << 12) | ((d as u16) as u32 & 0xfff)
    }
    fn mftb(rd: u32, tbr: u32) -> u32 {
        let spr = ((tbr & 31) << 5) | ((tbr >> 5) & 31);
        (31 << 26) | (rd << 21) | (spr << 11) | (371 << 1)
    }

    // Main exercise block (compiled as ONE continuous block with zero evaluator breaks!):
    //  - scalar FP (`fadd`, `fmadd`, `fcmpu`, `fctiwz`, `mffs`) + `stfiwx`
    //  - paired-single (`ps_add`, `ps_madd`, `ps_merge01`)
    //  - `mtspr GQR0` + `mfspr GQR0` + `psq_st`, `psq_stu`, `psq_l`, `psq_lu`
    //  - `dcbt`, `dcbf`, `dcbst`, `dcbz`
    //  - `mfmsr`, `mftb`, `mftbu`
    // Loops back with `bdnz` so linked blocks also exercise `mftb`/`mftbu` with nonzero `EXEC_REG`.
    let program = [
        // GQR0 = 0x0000_0000 (float32 load/store) written via r10, then read back to r11.
        mtspr(912, 10), // mtspr GQR0, r10
        mfspr(11, 912), // mfspr r11, GQR0
        // Scalar FP + CR + FPSCR + stfiwx
        a_form(63, 3, 1, 2, 0, 21, false),  // fadd f3, f1, f2
        a_form(63, 4, 3, 2, 1, 29, true),   // fmadd. f4, f3, f1, f2
        x_form(63, 1 << 2, 4, 3, 0, false), // fcmpu cr1, f4, f3
        x_form(63, 5, 0, 4, 15, false),     // fctiwz f5, f4
        x_form(63, 6, 0, 0, 583, false),    // mffs f6
        x_form(31, 5, 12, 13, 983, false),  // stfiwx f5, r12, r13
        // Paired-single arithmetic + merge
        a_form(4, 7, 1, 2, 0, 21, false), // ps_add f7, f1, f2
        a_form(4, 8, 7, 2, 1, 29, false), // ps_madd f8, f7, f1, f2
        x_form(4, 9, 7, 8, 560, false),   // ps_merge01 f9, f7, f8
        // Quantized paired-single stores & loads (pair + single, with & without update)
        psq_form(60, 9, 14, 0, 0, 0),    // psq_st f9, 0(r14), 0, 0
        psq_form(61, 8, 14, 1, 0, 16),   // psq_stu f8, 16(r14), 1, 0
        psq_form(56, 10, 14, 0, 0, -16), // psq_l f10, -16(r14), 0, 0
        psq_form(57, 11, 14, 1, 0, 0),   // psq_lu f11, 0(r14), 1, 0
        // Data-cache ops (`dcbt`, `dcbf`, `dcbst`, `dcbz`)
        x_form(31, 0, 15, 0, 278, false),  // dcbt r15, r0
        x_form(31, 0, 15, 0, 86, false),   // dcbf r15, r0
        x_form(31, 0, 15, 0, 54, false),   // dcbst r15, r0
        x_form(31, 0, 15, 0, 1014, false), // dcbz r15, r0
        // mfmsr + mftb + mftbu
        x_form(31, 16, 0, 0, 83, false), // mfmsr r16
        mftb(17, 268),                   // mftb r17
        mftb(18, 269),                   // mftbu r18
        // Reset r14 back by -16 so repeated iterations stay in bounds, loop via bdnz
        d_form(14, 14, 14, -16),         // addi r14, r14, -16
        bc_rel(16, 0, -(23 * 4), false), // bdnz start
    ];

    let setup = |jit: bool| {
        let mut m = make_machine(&program, jit, 2);
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_FP;
        m.cpu.spr[920] = ppc::HID2_PSE;
        m.cpu.ctr = 10;
        // Has bits outside GQR mask (0x3f07_3f07) so masking is verified while leaving scale=5, type=0.
        m.cpu.gpr[10] = 0xc588_c588;
        m.cpu.gpr[12] = DATA_EA;
        m.cpu.gpr[13] = 0x40;
        m.cpu.gpr[14] = DATA_EA + 0x80;
        m.cpu.gpr[15] = DATA_EA + 0x100;
        m.cpu.fpr[1] = [1.5f64.to_bits(), (-2.25f64).to_bits()];
        m.cpu.fpr[2] = [3.75f64.to_bits(), 0.5f64.to_bits()];
        // Pre-fill the dcbz target line with non-zero bytes so dcbz effect is verified.
        m.write_physical(DATA_PHYS + 0x100, &[0xaa; 32]).unwrap();
        m
    };

    let mut jit_m = setup(true);
    let mut ref_m = setup(false);

    // Run 6 iterations (6 * 24 = 144 instructions): iteration 1 fetches all 3 cache lines in the
    // evaluator, iteration 2 compiles all 24 instructions at CODE_EA as ONE continuous block, and
    // iterations 3..6 run compiled + self-linked with live mftb/mftbu progression.
    assert_eq!(jit_m.run(144), Stop::Budget);
    assert_eq!(ref_m.run(144), Stop::Budget);
    assert_same_state(&jit_m, &ref_m, "ext float+psq+cache+mfmsr+gqr+tb");

    let stats = jit_m.jit_stats();
    assert_eq!(
        stats.blocks_compiled, 1,
        "whole 24-insn loop should compile as 1 continuous block"
    );
    assert_eq!(stats.compile_stop_unsupported, 0);
    assert!(
        stats.op_float_ok >= 12,
        "expected float helper calls, got {}",
        stats.op_float_ok
    );
    assert_eq!(stats.op_float_abort, 0);
    assert_eq!(stats.op_psq_ok, 0, "float pairs in RAM need no call");
    assert_eq!(stats.op_psq_abort, 0);
    assert!(
        stats.op_cache_ok >= 12,
        "expected cache helper calls, got {}",
        stats.op_cache_ok
    );
    assert_eq!(stats.op_cache_abort, 0);
    assert!(
        stats.op_tb_reads >= 8,
        "expected tb helper calls, got {}",
        stats.op_tb_reads
    );
    assert_eq!(stats.mem_float_ok, 0, "stfiwx to RAM needs no call");
    assert!(
        stats.native_link_hits >= 2,
        "expected self-linked loop hits, got {}",
        stats.native_link_hits
    );

    // Verify clean mid-block aborts with dirty GPRs prior to the aborting instruction:
    //  Case 0: `fadd` with MSR_FP cleared
    //  Case 1: `psq_l` with HID2_PSE cleared
    //  Case 2: `mfmsr` with MSR_PR set (privilege fault)
    //  Case 3: `mtspr GQR0` with MSR_PR set (privilege fault)
    //  Case 4: `dcbz` on unmapped address (storage fault)
    let abort_cases: [(&str, [u32; 4], u32, u32, u32); 5] = [
        (
            "fadd MSR_FP=0",
            [
                d_form(14, 3, 3, 7),
                a_form(63, 3, 1, 2, 0, 21, false),
                d_form(14, 4, 4, 1),
                b_rel(-12, false),
            ],
            ppc::MSR_IR | ppc::MSR_DR,
            ppc::HID2_PSE,
            DATA_EA,
        ),
        (
            "psq_l HID2_PSE=0",
            [
                d_form(14, 3, 3, 7),
                psq_form(56, 10, 14, 0, 0, 0),
                d_form(14, 4, 4, 1),
                b_rel(-12, false),
            ],
            ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_FP,
            0,
            DATA_EA,
        ),
        (
            "mfmsr MSR_PR=1",
            [
                d_form(14, 3, 3, 7),
                x_form(31, 16, 0, 0, 83, false),
                d_form(14, 4, 4, 1),
                b_rel(-12, false),
            ],
            ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_PR,
            ppc::HID2_PSE,
            DATA_EA,
        ),
        (
            "mtspr GQR0 MSR_PR=1",
            [
                d_form(14, 3, 3, 7),
                mtspr(912, 10),
                d_form(14, 4, 4, 1),
                b_rel(-12, false),
            ],
            ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_PR,
            ppc::HID2_PSE,
            DATA_EA,
        ),
        (
            "dcbz unmapped",
            [
                d_form(14, 3, 3, 7),
                x_form(31, 0, 14, 0, 1014, false),
                d_form(14, 4, 4, 1),
                b_rel(-12, false),
            ],
            ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_FP,
            ppc::HID2_PSE,
            0x7000_0000,
        ),
    ];

    for (name, prog, abort_msr, abort_hid2, abort_r14) in abort_cases {
        let mut jm = make_machine(&prog, true, 1);
        let mut rm = make_machine(&prog, false, 1);
        for m in [&mut jm, &mut rm] {
            // Map user-mode access in IBAT0/DBAT0 (Vs=1, Vp=1) so MSR_PR=1 can fetch CODE_EA.
            m.cpu.spr[528] = 0x8000_01ff; // IBAT0U: BL=16MiB, Vs=1, Vp=1
            m.cpu.spr[536] = 0x8000_01ff; // DBAT0U: BL=16MiB, Vs=1, Vp=1
            // Install harmless `b .` stubs at DSI (0x300), Program (0x700), and FP-Unavail (0x800).
            let spin = b_rel(0, false).to_be_bytes();
            m.write_physical(0x300, &spin).unwrap();
            m.write_physical(0x700, &spin).unwrap();
            m.write_physical(0x800, &spin).unwrap();
            m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_FP;
            m.cpu.spr[920] = ppc::HID2_PSE;
            m.cpu.gpr[14] = DATA_EA;
        }
        if abort_msr & ppc::MSR_PR != 0 {
            // Execute just instruction 0 (`addi`) under `abort_msr` so `CODE_EA` compiles under
            // the user-mode `msr_key` and `ibat_gen` without taking the exception yet.
            for m in [&mut jm, &mut rm] {
                m.cpu.msr = abort_msr;
                m.cpu.spr[920] = abort_hid2;
                m.cpu.gpr[14] = abort_r14;
                m.cpu.pc = CODE_EA;
                m.sync_ibat_table();
                m.sync_dbat_table();
            }
            assert_eq!(jm.run(1), Stop::Budget);
            assert_eq!(rm.run(1), Stop::Budget);
            assert_same_state(&jm, &rm, &format!("abort warm {name}"));
            // Re-enter CODE_EA under same abort_msr: JIT admits the 4-insn block and aborts at idx 1.
            for m in [&mut jm, &mut rm] {
                m.cpu.pc = CODE_EA;
            }
            assert_eq!(jm.run(6), Stop::Budget);
            assert_eq!(rm.run(6), Stop::Budget);
            assert_same_state(&jm, &rm, &format!("abort exec {name}"));
            assert!(
                jm.jit_stats().fallbacks >= 1,
                "{name}: expected JIT mid-block abort"
            );
        } else {
            // Warm cleanly so block compiles under MSR_IR|MSR_DR|MSR_FP (same msr_key as abort_msr!).
            assert_eq!(jm.run(6), Stop::Budget);
            assert_eq!(rm.run(6), Stop::Budget);
            assert_same_state(&jm, &rm, &format!("clean warm {name}"));
            for m in [&mut jm, &mut rm] {
                m.cpu.msr = abort_msr;
                m.cpu.spr[920] = abort_hid2;
                m.cpu.gpr[14] = abort_r14;
                m.cpu.pc = CODE_EA;
            }
            assert_eq!(jm.run(6), Stop::Budget);
            assert_eq!(rm.run(6), Stop::Budget);
            assert_same_state(&jm, &rm, &format!("abort exec {name}"));
            assert!(
                jm.jit_stats().fallbacks >= 1,
                "{name}: expected JIT mid-block abort"
            );
        }
    }
}

fn bound_test_machine(program: &[u32], table: &'static crate::RuntimeTable, jit: bool) -> Machine {
    let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
    m.install(table).unwrap();
    m.map_boot_memory();
    let bytes: Vec<u8> = program.iter().flat_map(|w| w.to_be_bytes()).collect();
    m.write_physical(CODE_PHYS, &bytes).unwrap();
    m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_FP;
    m.cpu.pc = CODE_EA;
    if jit {
        m.set_jit(true);
        m.set_jit_threshold(1);
    }
    m
}

#[test]
fn jit_never_compiles_inside_a_bound_section() {
    // A bound section whose only entry is its first word; the loop runs at its other
    // (undiscovered) addresses, which the evaluator runs and the JIT must leave alone.
    const WORDS: [[u8; 4]; 8] = [
        d_form(14, 3, 3, 1).to_be_bytes(), // entry: addi r3, r3, 1 (never reached)
        d_form(14, 4, 4, 1).to_be_bytes(), // loop: addi r4, r4, 1
        d_form(14, 5, 5, 2).to_be_bytes(), // addi r5, r5, 2
        b_rel(-8, false).to_be_bytes(),    // b loop
        0x6000_0000u32.to_be_bytes(),
        0x6000_0000u32.to_be_bytes(),
        0x6000_0000u32.to_be_bytes(),
        0x6000_0000u32.to_be_bytes(),
    ];
    const ENTRIES: [[u8; 4]; 8] = [
        [0, 0, 0, 32],
        [0; 4],
        [0; 4],
        [0; 4],
        [0; 4],
        [0; 4],
        [0; 4],
        [0; 4],
    ];
    static TABLE: crate::RuntimeTable = crate::RuntimeTable {
        version: crate::INTERFACE_VERSION,
        regions: &[crate::Region {
            module: 0,
            section: 0,
            address: Some(CODE_EA),
            original: WORDS.as_flattened(),
            entries: ENTRIES.as_flattened(),
            relocations: &[],
            unresolved_offset: None,
            run: |_, _, _| unreachable!("the loop never reaches the section's entry"),
        }],
    };
    let program: Vec<u32> = WORDS.iter().map(|w| u32::from_be_bytes(*w)).collect();
    let setup = |jit: bool| {
        let mut m = bound_test_machine(&program, &TABLE, jit);
        assert!(m.compiled(CODE_PHYS, program[0]).is_ok());
        m.cpu.pc = CODE_EA + 4;
        m
    };
    let mut jit_m = setup(true);
    let mut ref_m = setup(false);
    for budget in [1, 2, 3, 7, 40, 300] {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("bound loop budget {budget}"));
    }
    assert!(jit_m.cpu.gpr[4] > 50);
    let stats = jit_m.jit_stats();
    assert_eq!(
        stats.blocks_compiled, 0,
        "the JIT compiled inside a bound section"
    );
    assert_eq!(stats.instructions_executed, 0);
    assert!(stats.compile_skip_bound >= 1);
}

#[test]
fn jit_blocks_leave_bind_probes_to_the_dispatcher_and_retire_when_misses_clear() {
    // A relocatable section that could bind wherever its first two words (`addi r5, r5, 2`,
    // `nop`) appear; its third word differs from the program, so every bind probe misses.
    const CANDIDATE: u32 = d_form(14, 5, 5, 2);
    const WORDS: [[u8; 4]; 3] = [
        CANDIDATE.to_be_bytes(),
        0x6000_0000u32.to_be_bytes(),
        d_form(14, 6, 6, 3).to_be_bytes(),
    ];
    const ENTRIES: [[u8; 4]; 3] = [[0, 0, 0, 32], [0; 4], [0; 4]];
    static TABLE: crate::RuntimeTable = crate::RuntimeTable {
        version: crate::INTERFACE_VERSION,
        regions: &[crate::Region {
            module: 0,
            section: 0,
            address: None,
            original: WORDS.as_flattened(),
            entries: ENTRIES.as_flattened(),
            relocations: &[],
            unresolved_offset: None,
            run: |_, _, _| unreachable!("the section never binds"),
        }],
    };
    // The candidate lies past what the loop's first probe answers for.
    const AT: usize = 9;
    // Whole rounds of the loop, so that blocks start only at its head and the candidate.
    const ROUNDS: [u64; 4] = [12, 24, 36, 300];
    let mut program = [0x6000_0000; AT + 3]; // nops
    program[0] = d_form(14, 4, 4, 1); // loop: addi r4, r4, 1
    program[AT] = CANDIDATE; // addi r5, r5, 2 (a bind candidate)
    program[AT + 2] = b_rel(-4 * (AT as i32 + 2), false); // b loop
    let candidate = CODE_EA + 4 * AT as u32;
    let mut jit_m = bound_test_machine(&program, &TABLE, true);
    let mut ref_m = bound_test_machine(&program, &TABLE, false);
    for m in [&mut jit_m, &mut ref_m] {
        // Only what has been fetched is compiled.
        m.fetch(candidate).unwrap();
    }
    for budget in ROUNDS {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("candidate loop budget {budget}"));
    }
    let stats = jit_m.jit_stats();
    // The first block stopped before the unprobed candidate; the one starting at the
    // candidate compiled after its probe missed.
    assert_eq!(stats.compile_stop_bindable, 1);
    assert_eq!(stats.bindable_blocks, 1);
    assert_eq!(stats.bindable_retired, 0);
    assert!(stats.instructions_executed > 200);

    // An `icbi` of a line the miss did not read keeps it (spec 01 section 7): nothing retires.
    jit_m.invalidate(DATA_EA).unwrap();
    ref_m.invalidate(DATA_EA).unwrap();
    assert_eq!(jit_m.jit_stats().bindable_retired, 0);
    for budget in ROUNDS {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(
            &jit_m,
            &ref_m,
            &format!("after icbi elsewhere budget {budget}"),
        );
    }
    assert_eq!(jit_m.jit_stats().bindable_blocks, 1);

    // An `icbi` of the candidate's line forgets the miss: the block relying on it retires
    // with the line, the dispatcher probes the candidate again, and the block compiles anew.
    jit_m.invalidate(candidate).unwrap();
    ref_m.invalidate(candidate).unwrap();
    for budget in ROUNDS {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("after icbi budget {budget}"));
    }
    assert_eq!(jit_m.jit_stats().bindable_blocks, 2);
}

#[test]
fn bind_probe_misses_hold_until_an_icbi_of_a_line_they_read() {
    // A section matching the program's first two words but not its third. Its probe reads
    // the program's line, which the fetch holds, so only an `icbi` of that line forgets it.
    const CANDIDATE: u32 = d_form(14, 5, 5, 2);
    const WORDS: [[u8; 4]; 3] = [
        CANDIDATE.to_be_bytes(),
        0x6000_0000u32.to_be_bytes(),
        d_form(14, 6, 6, 3).to_be_bytes(),
    ];
    const ENTRIES: [[u8; 4]; 3] = [[0, 0, 0, 32], [0; 4], [0; 4]];
    static TABLE: crate::RuntimeTable = crate::RuntimeTable {
        version: crate::INTERFACE_VERSION,
        regions: &[crate::Region {
            module: 0,
            section: 0,
            address: None,
            original: WORDS.as_flattened(),
            entries: ENTRIES.as_flattened(),
            relocations: &[],
            unresolved_offset: None,
            run: |_, _, _| unreachable!("the section never binds"),
        }],
    };
    let program = [CANDIDATE, 0x6000_0000, b_rel(-8, false)];
    let mut m = bound_test_machine(&program, &TABLE, false);
    assert_eq!(m.run(3), Stop::Budget);
    let key = (CODE_PHYS, CODE_EA);
    assert!(m.code.bind_probe(key.0, key.1, CANDIDATE, None) == crate::code::BindProbe::Missed);
    m.invalidate(DATA_EA).unwrap();
    assert!(m.code.bind_probe(key.0, key.1, CANDIDATE, None) == crate::code::BindProbe::Missed);
    m.invalidate(CODE_EA).unwrap();
    assert!(m.code.bind_probe(key.0, key.1, CANDIDATE, None) == crate::code::BindProbe::Open);

    // A save keeps the miss but not the lines it read, so once restored any `icbi` forgets it.
    m.cpu.pc = CODE_EA;
    assert_eq!(m.run(3), Stop::Budget);
    assert!(m.code.bind_probe(key.0, key.1, CANDIDATE, None) == crate::code::BindProbe::Missed);
    let visibility = m.code.visibility();
    m.code.restore_visibility(visibility).unwrap();
    m.jit_invalidate_all();
    assert!(m.code.bind_probe(key.0, key.1, CANDIDATE, None) == crate::code::BindProbe::Missed);
    m.invalidate(DATA_EA).unwrap();
    assert!(m.code.bind_probe(key.0, key.1, CANDIDATE, None) == crate::code::BindProbe::Open);
}

#[test]
fn jit_blocks_rule_out_entry_candidates_by_the_next_word() {
    // The section starts with the program's `addi r5, r5, 2` but continues with a `nop`
    // where the program branches, so it can never bind there: no block stops or depends on
    // a bind probe, and an `icbi` elsewhere retires nothing.
    const CANDIDATE: u32 = d_form(14, 5, 5, 2);
    const WORDS: [[u8; 4]; 2] = [CANDIDATE.to_be_bytes(), 0x6000_0000u32.to_be_bytes()];
    const ENTRIES: [[u8; 4]; 2] = [[0, 0, 0, 32], [0; 4]];
    static TABLE: crate::RuntimeTable = crate::RuntimeTable {
        version: crate::INTERFACE_VERSION,
        regions: &[crate::Region {
            module: 0,
            section: 0,
            address: None,
            original: WORDS.as_flattened(),
            entries: ENTRIES.as_flattened(),
            relocations: &[],
            unresolved_offset: None,
            run: |_, _, _| unreachable!("the section never binds"),
        }],
    };
    let program = [
        d_form(14, 4, 4, 1), // loop: addi r4, r4, 1
        CANDIDATE,           // addi r5, r5, 2
        b_rel(-8, false),    // b loop
    ];
    let mut jit_m = bound_test_machine(&program, &TABLE, true);
    let mut ref_m = bound_test_machine(&program, &TABLE, false);
    for budget in [1, 2, 3, 7, 40, 300] {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("ruled-out loop budget {budget}"));
    }
    jit_m.invalidate(DATA_EA).unwrap();
    ref_m.invalidate(DATA_EA).unwrap();
    for budget in [1, 2, 3, 7, 40, 300] {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(
            &jit_m,
            &ref_m,
            &format!("ruled-out after icbi budget {budget}"),
        );
    }
    let stats = jit_m.jit_stats();
    assert_eq!(stats.compile_stop_bindable, 0);
    assert_eq!(stats.bindable_blocks, 0);
    assert_eq!(stats.bindable_retired, 0);
    assert!(stats.instructions_executed > 400);
}

#[test]
fn jit_plain_mem1_loads_are_direct_while_copies_are_pending() {
    let program = [
        d_form(32, 10, 3, 0),                   // loop: lwz r10, 0(r3)
        d_form(40, 11, 3, 4),                   // lhz r11, 4(r3)
        d_form(34, 12, 3, 6),                   // lbz r12, 6(r3)
        d_form(42, 13, 3, 8),                   // lha r13, 8(r3)
        xo_form(14, 14, 10, false, 266, false), // add r14, r14, r10
        d_form(36, 14, 3, 0x40),                // stw r14, 0x40(r3)
        b_rel(-24, false),                      // b loop
    ];
    let setup = |jit: bool| {
        let mut m = make_machine(&program, jit, 1);
        m.write_physical(
            DATA_PHYS,
            &[0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 0x80, 0x01],
        )
        .unwrap();
        m.cpu.gpr[3] = DATA_EA;
        // As with a pending EFB copy elsewhere in RAM: the plain MEM1 read bit is cleared.
        m.test_pending_copies = true;
        m
    };
    let mut jit_m = setup(true);
    let mut ref_m = setup(false);
    assert_eq!(jit_m.run(700), Stop::Budget);
    assert_eq!(ref_m.run(700), Stop::Budget);
    assert_same_state(&jit_m, &ref_m, "loads with copies pending");
    assert_eq!(
        jit_m.fast_mem_mask & 1,
        0,
        "the plain MEM1 read bit must be clear"
    );
    let stats = jit_m.jit_stats();
    assert!(stats.mem_load_direct > 300, "{stats:?}");
    assert_eq!(stats.mem_load_slow_ok, 0);

    // A pending copy on the loaded line sends the loads through the helper, which resolves it.
    for m in [&mut jit_m, &mut ref_m] {
        m.copy_lines[(DATA_PHYS >> crate::gfx::output::COPY_LINE_SHIFT) as usize].set(1);
    }
    assert_eq!(jit_m.run(700), Stop::Budget);
    assert_eq!(ref_m.run(700), Stop::Budget);
    assert_same_state(&jit_m, &ref_m, "loads from a line with a pending copy");
    let marked = jit_m.jit_stats();
    assert!(marked.mem_load_slow_ok > 300, "{marked:?}");
    assert_eq!(marked.mem_load_direct, stats.mem_load_direct);
}

#[test]
fn jit_mtmsr_ends_blocks_and_matches_evaluator_across_decrementer_interrupts() {
    // The interrupt-masking pattern of OS critical sections: clear EE, work, restore. The
    // decrementer handler rearms DEC, so restores regularly find an interrupt due, and the
    // JIT must hand those to the evaluator.
    const PROGRAM: [u32; 9] = [
        x_form(31, 3, 0, 0, 83, false),     // loop: mfmsr r3
        m_form(21, 3, 4, 0, 17, 15, false), // rlwinm r4, r3, 0, 17, 15 (clear EE)
        x_form(31, 4, 0, 0, 146, false),    // mtmsr r4
        d_form(14, 5, 5, 1),                // addi r5, r5, 1
        x_form(31, 4, 0, 0, 146, false),    // mtmsr r4 again (no change)
        d_form(14, 8, 8, 3),                // addi r8, r8, 3
        x_form(31, 3, 0, 0, 146, false),    // mtmsr r3 (restore EE)
        d_form(14, 6, 6, 1),                // addi r6, r6, 1
        b_rel(-32, false),                  // b loop
    ];
    const HANDLER: [u32; 4] = [
        d_form(14, 7, 7, 1),  // addi r7, r7, 1
        d_form(14, 9, 0, 29), // li r9, 29
        mtspr(22, 9),         // mtdec r9
        0x4c00_0064,          // rfi
    ];
    for threshold in [1, 2, 64] {
        let setup = |jit: bool| {
            let mut m = make_machine(&PROGRAM, jit, threshold);
            let handler_bytes: Vec<u8> = HANDLER.iter().flat_map(|w| w.to_be_bytes()).collect();
            m.write_physical(0x900, &handler_bytes).unwrap();
            m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_EE;
            m.cpu.spr[22] = 13;
            m
        };
        let mut jit_m = setup(true);
        let mut ref_m = setup(false);
        for budget in [1, 2, 3, 5, 7, 11, 40, 97, 350, 800, 2_000, 5_000] {
            assert_eq!(jit_m.run(budget), Stop::Budget);
            assert_eq!(ref_m.run(budget), Stop::Budget);
            assert_same_state(
                &jit_m,
                &ref_m,
                &format!("mtmsr threshold {threshold} budget {budget}"),
            );
        }
        assert!(
            jit_m.cpu.gpr[7] > 10,
            "the decrementer handler should have run: r7={} r5={} {:?}",
            jit_m.cpu.gpr[7],
            jit_m.cpu.gpr[5],
            jit_m.jit_stats()
        );
        let stats = jit_m.jit_stats();
        assert!(stats.op_mtmsr_ok > 100, "threshold {threshold}: {stats:?}");
        // Restores that found the decrementer due went to the evaluator.
        assert!(
            stats.op_mtmsr_refused > 0,
            "threshold {threshold}: {stats:?}"
        );
        assert!(stats.instructions_executed > 1000);
    }
}

#[test]
fn jit_mtmsr_hands_other_msr_changes_to_the_evaluator() {
    // Changing FP (not just EE) must leave the JIT: the evaluator applies it and services.
    const PROGRAM: [u32; 6] = [
        x_form(31, 3, 0, 0, 146, false), // loop: mtmsr r3 (FP on)
        d_form(14, 5, 5, 1),             // addi r5, r5, 1
        x_form(31, 4, 0, 0, 146, false), // mtmsr r4 (FP off)
        d_form(14, 6, 6, 1),             // addi r6, r6, 1
        b_rel(-16, false),               // b loop
        0x6000_0000,
    ];
    let setup = |jit: bool| {
        let mut m = make_machine(&PROGRAM, jit, 1);
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR;
        m.cpu.gpr[3] = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_FP;
        m.cpu.gpr[4] = ppc::MSR_IR | ppc::MSR_DR;
        m
    };
    let mut jit_m = setup(true);
    let mut ref_m = setup(false);
    for budget in [1, 2, 3, 7, 40, 300] {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("msr fp budget {budget}"));
    }
    let stats = jit_m.jit_stats();
    assert_eq!(stats.op_mtmsr_ok, 0);
    assert!(stats.op_mtmsr_refused > 10, "{stats:?}");
}

#[test]
fn jit_native_indirect_dispatch_blr_and_bctr_match_evaluator_across_limits_and_icbi() {
    // Layout:
    //   0x00: helper_before (blr returns FORWARD to caller!)
    //   0x0c: loop entry: calls helper_before (bl), calls helper_after (bl),
    //         dispatches via bctr between two targets, loops back.
    //   0x40: helper_after (blr returns BACKWARD to caller!)
    //   0x4c: ctr_target_a -> jumps back to loop
    //   0x58: ctr_target_b -> jumps back to loop
    const BLR: u32 = 0x4e80_0020;
    const BCTR: u32 = 0x4e80_0420;
    let target_a_ea = CODE_EA + 19 * 4;
    let target_b_ea = CODE_EA + 22 * 4;
    let program = [
        // [0] helper_before: addi r5, r5, 3; xor r5, r5, r6; blr (returns forward to [5])
        d_form(14, 5, 5, 3),
        x_form(31, 5, 5, 6, 316, false),
        BLR,
        // [3] entry: set up r10 = target_a_ea, r11 = target_b_ea (executed once)
        0x6000_0000, // nop (padding; loop starts at [4])
        // [4] loop:
        b_rel(-16, true),         // [4] bl helper_before (LR = [5])
        b_rel(11 * 4, true),      // [5] bl helper_after (LR = [6])
        d_form(14, 6, 6, 1),      // [6] addi r6, r6, 1
        d_form(28, 6, 7, 1),      // [7] andi. r7, r6, 1
        bc_rel(12, 2, 12, false), // [8] beq -> [11] (pick target_b)
        mtspr(9, 10),             // [9] mtctr r10 (target_a)
        b_rel(8, false),          // [10] b [12]
        mtspr(9, 11),             // [11] mtctr r11 (target_b)
        BCTR,                     // [12] bctr -> target_a or target_b
        0x6000_0000,              // [13] pad
        0x6000_0000,              // [14] pad
        0x6000_0000,              // [15] pad
        // [16] helper_after: addi r5, r5, 7; add r5, r5, r6; blr (returns backward to [6]!)
        d_form(14, 5, 5, 7),
        xo_form(5, 5, 6, false, 266, false),
        BLR,
        // [19] target_a: addi r8, r8, 1; addi r5, r5, 11; b loop ([4])
        d_form(14, 8, 8, 1),
        d_form(14, 5, 5, 11),
        b_rel(-17 * 4, false),
        // [22] target_b: addi r9, r9, 1; addi r5, r5, 13; b loop ([4])
        d_form(14, 9, 9, 1),
        d_form(14, 5, 5, 13),
        b_rel(-20 * 4, false),
    ];

    let setup = |jit: bool| {
        let mut m = make_machine(&program, jit, 2);
        m.cpu.pc = CODE_EA + 4 * 4;
        m.cpu.gpr[10] = target_a_ea;
        m.cpu.gpr[11] = target_b_ea;
        m
    };

    let mut jit_m = setup(true);
    let mut ref_m = setup(false);

    // Run across small remainders, the 2,048 service interval boundary, and multi-thousand budgets.
    for budget in [1, 2, 3, 5, 7, 11, 19, 64, 250, 2047, 2048, 2049, 4100] {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(
            &jit_m,
            &ref_m,
            &format!("indirect dispatch budget {budget}"),
        );
    }

    let stats = jit_m.jit_stats();
    assert!(
        stats.native_indirect_hits > 1000,
        "expected >1000 native indirect dispatches, got {stats:?}"
    );
    assert!(
        stats.successor_cache_hits < 50,
        "expected almost no Rust successor-cache fallbacks, got {stats:?}"
    );
    assert!(jit_m.cpu.gpr[8] > 100 && jit_m.cpu.gpr[9] > 100);

    // Modify target_a in RAM and invalidate its cache line via `icbi`: native dispatch table must
    // drop the stale entry so the updated immediate takes effect immediately.
    let patched_insn = d_form(14, 5, 5, 99).to_be_bytes();
    for m in [&mut jit_m, &mut ref_m] {
        m.write_physical(CODE_PHYS + 20 * 4, &patched_insn).unwrap();
        m.invalidate(target_a_ea).unwrap();
    }
    for budget in [1, 7, 64, 500] {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(
            &jit_m,
            &ref_m,
            &format!("indirect post-icbi budget {budget}"),
        );
    }
    let after = jit_m.jit_stats();
    assert!(after.native_indirect_hits > stats.native_indirect_hits);
}

#[test]
fn jit_mtmsr_start_mid_block_inline_and_supervisor_sprs_match_evaluator() {
    // 1. Call-based OSDisableInterrupts (`mfmsr; rlwinm; mtmsr; blr`) and OSRestoreInterrupts
    //    (starting directly with `mtmsr r3; blr`), plus a mid-block `mtmsr` followed by an
    //    aborting unmapped load on one iteration, with active decrementer interrupts.
    const BLR: u32 = 0x4e80_0020;
    const PROGRAM: [u32; 14] = [
        // [0] loop:
        b_rel(6 * 4, true),  // [0] bl disable_irqs
        d_form(14, 5, 5, 1), // [1] addi r5, r5, 1
        b_rel(8 * 4, true),  // [2] bl restore_irqs (starts with mtmsr!)
        d_form(14, 6, 6, 1), // [3] addi r6, r6, 1
        b_rel(-16, false),   // [4] b loop
        0x6000_0000,         // [5] pad
        // [6] disable_irqs (1 single block: mfmsr, rlwinm, mtmsr, blr):
        x_form(31, 3, 0, 0, 83, false),     // [6] mfmsr r3
        m_form(21, 3, 4, 0, 17, 15, false), // [7] rlwinm r4, r3, 0, 17, 15
        x_form(31, 4, 0, 0, 146, false),    // [8] mtmsr r4 (inline quiet clear-EE!)
        BLR,                                // [9] blr
        // [10] restore_irqs (1 single block starting at mtmsr!):
        x_form(31, 3, 0, 0, 146, false), // [10] mtmsr r3
        BLR,                             // [11] blr
        0x6000_0000,
        0x6000_0000,
    ];
    const HANDLER: [u32; 4] = [
        d_form(14, 7, 7, 1),  // addi r7, r7, 1
        d_form(14, 9, 0, 31), // li r9, 31
        mtspr(22, 9),         // mtdec r9
        0x4c00_0064,          // rfi
    ];

    for threshold in [1, 2, 16] {
        let setup = |jit: bool| {
            let mut m = make_machine(&PROGRAM, jit, threshold);
            let handler_bytes: Vec<u8> = HANDLER.iter().flat_map(|w| w.to_be_bytes()).collect();
            m.write_physical(0x900, &handler_bytes).unwrap();
            m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_EE;
            m.cpu.spr[22] = 17;
            m
        };
        let mut jit_m = setup(true);
        let mut ref_m = setup(false);
        for budget in [1, 2, 3, 5, 7, 11, 37, 250, 2048, 5000] {
            assert_eq!(jit_m.run(budget), Stop::Budget);
            assert_eq!(ref_m.run(budget), Stop::Budget);
            assert_same_state(
                &jit_m,
                &ref_m,
                &format!("mtmsr start/mid threshold={threshold} budget={budget}"),
            );
        }
        let stats = jit_m.jit_stats();
        assert!(
            stats.op_mtmsr_inline > 200,
            "expected inline clear-EE mtmsr hits, got {stats:?}"
        );
        assert!(
            stats.op_mtmsr_ok > stats.op_mtmsr_inline + 100,
            "expected both inline and helper mtmsr hits (restore_irqs compiled!), got {stats:?}"
        );
        assert!(
            stats.op_mtmsr_refused > 0,
            "expected decrementer-due mtmsr refusals, got {stats:?}"
        );
        assert!(
            stats.native_indirect_hits > 400,
            "expected native blr dispatches from disable/restore, got {stats:?}"
        );
        assert!(jit_m.cpu.gpr[7] > 10);
    }

    // 2. Mid-block `mtmsr` followed by an aborting load verifies exact post-`mtmsr` interval.
    let abort_prog = [
        x_form(31, 4, 0, 0, 146, false), // [0] mtmsr r4 (clear EE -> interval resets to 0)
        d_form(14, 5, 5, 1),             // [1] addi r5, r5, 1
        d_form(32, 6, 8, 0),             // [2] lwz r6, 0(r8) (aborts when r8 unmapped)
        x_form(31, 3, 0, 0, 146, false), // [3] mtmsr r3 (restore EE)
        b_rel(-16, false),               // [4] b loop
    ];
    let mut jm = make_machine(&abort_prog, true, 1);
    let mut rm = make_machine(&abort_prog, false, 1);
    for m in [&mut jm, &mut rm] {
        let spin = b_rel(0, false).to_be_bytes();
        m.write_physical(0x300, &spin).unwrap();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_EE;
        m.cpu.gpr[3] = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_EE;
        m.cpu.gpr[4] = ppc::MSR_IR | ppc::MSR_DR;
        m.cpu.gpr[8] = DATA_EA;
    }
    // Warm and compile the 5-insn block cleanly.
    assert_eq!(jm.run(20), Stop::Budget);
    assert_eq!(rm.run(20), Stop::Budget);
    assert_same_state(&jm, &rm, "mid-block mtmsr warm");
    // Now point r8 at an unmapped address so insn [2] aborts AFTER insn [0] reset interval.
    for m in [&mut jm, &mut rm] {
        m.cpu.gpr[8] = 0x7000_0000;
    }
    assert_eq!(jm.run(6), Stop::Budget);
    assert_eq!(rm.run(6), Stop::Budget);
    assert_same_state(&jm, &rm, "mid-block mtmsr then load abort");

    // 3. Supervisor SPRs (DSISR=18, DAR=19, SRR0=26, SRR1=27, SPRG0..3=272..=275) inline R/W +
    //    privilege-fault abort when MSR_PR=1.
    let spr_prog = [
        mtspr(18, 3),
        mtspr(19, 4),
        mtspr(26, 5),
        mtspr(27, 6),
        mtspr(272, 7),
        mtspr(273, 8),
        mtspr(274, 9),
        mtspr(275, 10),
        mfspr(11, 18),
        mfspr(12, 19),
        mfspr(13, 26),
        mfspr(14, 27),
        mfspr(15, 272),
        mfspr(16, 273),
        mfspr(17, 274),
        mfspr(18, 275),
        d_form(14, 3, 3, 1),
        b_rel(-17 * 4, false),
    ];
    let mut jm = make_machine(&spr_prog, true, 2);
    let mut rm = make_machine(&spr_prog, false, 2);
    for m in [&mut jm, &mut rm] {
        for (index, value) in m.cpu.gpr[3..=10].iter_mut().enumerate() {
            *value = 0x1000_0000 + (index as u32 + 3) * 0x1111;
        }
    }
    assert_eq!(jm.run(108), Stop::Budget);
    assert_eq!(rm.run(108), Stop::Budget);
    assert_same_state(&jm, &rm, "supervisor sprs R/W");
    assert_eq!(jm.jit_stats().blocks_compiled, 1);
    assert_eq!(jm.jit_stats().compile_stop_unsupported, 0);
    assert_eq!(jm.jit_stats().instructions_compiled, 18);

    // Privilege check: user mode (`MSR_PR=1`) must abort to Program exception (0x700).
    let priv_prog = [
        d_form(14, 3, 3, 5),
        mfspr(11, 272), // mfsprg0 -> privileged!
        b_rel(-8, false),
    ];
    let mut jm = make_machine(&priv_prog, true, 1);
    let mut rm = make_machine(&priv_prog, false, 1);
    for m in [&mut jm, &mut rm] {
        m.cpu.spr[528] = 0x8000_01ff;
        m.cpu.spr[536] = 0x8000_01ff;
        let spin = b_rel(0, false).to_be_bytes();
        m.write_physical(0x700, &spin).unwrap();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_PR;
        m.sync_ibat_table();
        m.sync_dbat_table();
    }
    assert_eq!(jm.run(1), Stop::Budget);
    assert_eq!(rm.run(1), Stop::Budget);
    assert_same_state(&jm, &rm, "sprg0 priv warm");
    for m in [&mut jm, &mut rm] {
        m.cpu.pc = CODE_EA;
    }
    assert_eq!(jm.run(6), Stop::Budget);
    assert_eq!(rm.run(6), Stop::Budget);
    assert_same_state(&jm, &rm, "sprg0 priv fault");
    assert!(jm.jit_stats().fallbacks >= 1);
}

#[test]
fn jit_superblock_deferred_dead_cr_side_exits_and_noncontiguous_icbi_match_evaluator() {
    // Superblock with:
    //   - compare + fused forward conditional branch (`beq side1`) whose CR0 is overwritten later
    //     on the hot path (triggers deferred dead-CR elision; taken side1 must still leave exact
    //     CR0 including XER[SO]!)
    //   - unconditional forward jump (`b +0x34` to cache line 2 at `CODE_EA + 0x40`)
    //   - second compare overwriting CR0 + conditional branch (`blt side2`)
    //   - backward loop back to CODE_EA (self-looping pinned superblock!)
    let seg0 = [
        // [0] CODE_EA + 0x00:
        d_form(11, 0, 3, 0), // cmpwi cr0, r3, 0  (deferred to side1, elided on hot path!)
        bc_rel(12, 2, 16, false), // beq side1 (offset 0x14)
        d_form(14, 4, 4, 1), // addi r4, r4, 1    (preserves NZCV!)
        b_rel(0x34, false),  // b CODE_EA + 0x40  (forward jump to cache line 2!)
        0x6000_0000,         // pad
        // [5] CODE_EA + 0x14 (side1): capture CR into r8 so CR exactness is doubly checked!
        x_form(31, 8, 0, 0, 19, false), // mfcr r8
        d_form(14, 3, 3, 1),            // addi r3, r3, 1
        b_rel(-28, false),              // b CODE_EA
    ];
    let seg2 = [
        // CODE_EA + 0x40 (cache line 2):
        d_form(11, 0, 3, 5),      // cmpwi cr0, r3, 5  (overwrites CR0!)
        bc_rel(12, 0, 16, false), // blt side2 (offset 0x54)
        d_form(14, 5, 5, 10),     // addi r5, r5, 10
        d_form(14, 3, 0, 0),      // li r3, 0 (wrap r3 back to 0 so next iter hits side1!)
        b_rel(-0x50, false),      // b CODE_EA (self-loop!)
        // CODE_EA + 0x54 (side2):
        d_form(14, 6, 6, 1), // addi r6, r6, 1
        d_form(14, 3, 3, 1), // addi r3, r3, 1
        b_rel(-0x5c, false), // b CODE_EA
    ];

    let setup = |jit: bool| {
        let mut m = make_machine(&seg0, jit, 3);
        let seg2_bytes: Vec<u8> = seg2.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(CODE_PHYS + 0x40, &seg2_bytes).unwrap();
        // Start with r3 = 1 so iterations 1..3 fetch both cache lines and warm all paths.
        m.cpu.gpr[3] = 1;
        m.cpu.xer = ppc::XER_SO;
        m
    };
    let mut jit_m = setup(true);
    let mut ref_m = setup(false);

    // Run across every budget remainder to exercise hot path, side1 (deferred CR + XER_SO!),
    // side2, and pinned self-looping.
    for budget in [120u64, 1, 2, 3, 5, 7, 11, 13, 19, 37, 250, 2048, 2500] {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("superblock budget {budget}"));
    }

    let stats = jit_m.jit_stats();
    assert!(
        stats.superblocks_compiled >= 1,
        "expected compiled superblock, got {stats:?}"
    );
    assert!(
        stats.side_exits_compiled >= 2,
        "expected >=2 side exits, got {stats:?}"
    );
    assert!(
        stats.dead_cr_elided >= 1,
        "expected deferred dead-CR elision, got {stats:?}"
    );
    assert!(
        stats.pinned_loops_compiled >= 1,
        "expected pinned self-loop superblock, got {stats:?}"
    );
    assert!(
        jit_m.cpu.gpr[4] > 50 && jit_m.cpu.gpr[5] > 50 && jit_m.cpu.gpr[6] > 50,
        "expected all branches taken: r4={} r5={} r6={}",
        jit_m.cpu.gpr[4],
        jit_m.cpu.gpr[5],
        jit_m.cpu.gpr[6]
    );

    // `icbi` on the UNUSED middle cache line (CODE_EA + 0x20) must NOT falsely invalidate.
    let inv_before = jit_m.jit_stats().invalidations;
    jit_m.invalidate(CODE_EA + 0x20).unwrap();
    ref_m.invalidate(CODE_EA + 0x20).unwrap();
    assert_eq!(jit_m.jit_stats().invalidations, inv_before);

    // Patch and `icbi` cache line 2 (CODE_EA + 0x40): MUST invalidate the superblock!
    let patched = d_form(14, 5, 5, 77).to_be_bytes();
    for m in [&mut jit_m, &mut ref_m] {
        m.write_physical(CODE_PHYS + 0x48, &patched).unwrap();
        m.invalidate(CODE_EA + 0x40).unwrap();
    }
    assert!(jit_m.jit_stats().invalidations > inv_before);
    for budget in [1, 7, 50, 300] {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("superblock post-icbi {budget}"));
    }

    // Verify XER[SO] mutation prevents unsafe CR deferral before a side exit.
    let xer_prog = [
        d_form(11, 0, 3, 0),                // cmpwi cr0, r3, 0 (captures old XER[SO]=0!)
        xo_form(7, 8, 9, true, 266, false), // addo r7, r8, r9 (sets XER[SO]=1!)
        bc_rel(12, 2, 12, false),           // beq side_exit (must see CR0[SO]=0, NOT 1!)
        d_form(11, 0, 3, 1),                // cmpwi cr0, r3, 1
        b_rel(-16, false),                  // b start
        x_form(31, 10, 0, 0, 19, false),    // side_exit: mfcr r10
        b_rel(0, false),                    // b .
    ];
    let mut jm = make_machine(&xer_prog, true, 1);
    let mut rm = make_machine(&xer_prog, false, 1);
    for m in [&mut jm, &mut rm] {
        m.cpu.gpr[3] = 1; // warm hot path first
        m.cpu.gpr[8] = 0x7fff_ffff;
        m.cpu.gpr[9] = 1;
        m.cpu.xer = 0;
    }
    assert_eq!(jm.run(20), Stop::Budget);
    assert_eq!(rm.run(20), Stop::Budget);
    assert_same_state(&jm, &rm, "xer_so warm");
    // Now set r3 = 0 and clear XER so addo sets SO=1 AFTER cmpwi cr0, r3, 0.
    for m in [&mut jm, &mut rm] {
        m.cpu.pc = CODE_EA;
        m.cpu.gpr[3] = 0;
        m.cpu.xer = 0;
    }
    assert_eq!(jm.run(6), Stop::Budget);
    assert_eq!(rm.run(6), Stop::Budget);
    assert_same_state(&jm, &rm, "xer_so side exit CR0[SO]");
}

#[test]
fn jit_pinned_self_loop_exact_across_budget_remainders_decrementer_and_multi_iter_aborts() {
    struct MmioBus;
    impl Bus for MmioBus {
        fn read(&mut self, physical: u32, _width: u8) -> BusRead {
            if physical == 0x0c00_0000 {
                BusRead::Value(0xdead_beef)
            } else {
                BusRead::Unclaimed
            }
        }
        fn write(&mut self, physical: u32, _width: u8, _value: u32) -> BusWrite {
            if physical == 0x0c00_0004 {
                BusWrite::Handled
            } else {
                BusWrite::Unclaimed
            }
        }
    }

    // 7-GPR pinned self-loop (`r3, r4, r5, r6, r7, r8, r9`):
    //   loads, arithmetic, stores, and `bdnz loop` back-edge.
    // On iteration 1..N it runs cleanly in pinned regs (zero GPR flush/reload), and when `r9`
    // is pointed at MMIO it aborts mid-loop (both on iteration 1 and after multiple pinned iters!).
    const PROGRAM: [u32; 7] = [
        d_form(32, 4, 3, 0),                 // [0] lwz r4, 0(r3)
        xo_form(5, 5, 4, false, 266, false), // [1] add r5, r5, r4
        d_form(36, 5, 6, 0),                 // [2] stw r5, 0(r6)
        d_form(32, 7, 8, 0),                 // [3] lwz r7, 0(r8)
        xo_form(5, 5, 7, false, 266, false), // [4] add r5, r5, r7
        d_form(14, 9, 9, 1),                 // [5] addi r9, r9, 1
        bc_rel(16, 0, -24, false),           // [6] bdnz loop
    ];
    const HANDLER: [u32; 4] = [
        d_form(14, 10, 10, 1), // addi r10, r10, 1
        d_form(14, 11, 0, 23), // li r11, 23
        mtspr(22, 11),         // mtdec r11
        0x4c00_0064,           // rfi
    ];

    let setup = |jit: bool, init_dec: u32| {
        let mut m = Machine::new(Config::new(Profile::GameCube), MmioBus);
        m.map_boot_memory();
        m.cpu.spr[540] = 0xcc00_0003; // DBAT2U: 128 KiB MMIO
        m.cpu.spr[541] = 0x0c00_002a;
        let bytes: Vec<u8> = PROGRAM.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(CODE_PHYS, &bytes).unwrap();
        let handler_bytes: Vec<u8> = HANDLER.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(0x900, &handler_bytes).unwrap();
        m.write_physical(DATA_PHYS, &0x0000_0013u32.to_be_bytes())
            .unwrap();
        m.write_physical(DATA_PHYS + 16, &0x0000_0029u32.to_be_bytes())
            .unwrap();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_EE;
        m.cpu.pc = CODE_EA;
        m.cpu.gpr[3] = DATA_EA;
        m.cpu.gpr[6] = DATA_EA + 8;
        m.cpu.gpr[8] = DATA_EA + 16;
        m.cpu.ctr = 10_000;
        m.cpu.spr[22] = init_dec;
        if jit {
            m.set_jit(true);
            m.set_jit_threshold(1);
        }
        m
    };

    for init_dec in [7u32, 13, 19] {
        let mut jit_m = setup(true, init_dec);
        let mut ref_m = setup(false, init_dec);
        for budget in [14u64, 50, 2500]
            .into_iter()
            .chain(1u64..=25)
            .chain([64, 2047, 2048, 2049])
        {
            assert_eq!(jit_m.run(budget), Stop::Budget);
            assert_eq!(ref_m.run(budget), Stop::Budget);
            assert_same_state(
                &jit_m,
                &ref_m,
                &format!("pinned loop dec={init_dec} budget={budget}"),
            );
        }
        let stats = jit_m.jit_stats();
        assert_eq!(stats.pinned_loops_compiled, 1);
        assert!(
            stats.pinned_loop_iters > 500,
            "expected >500 pinned loop iters, got {stats:?}"
        );
        assert!(jit_m.cpu.gpr[10] > 5);
    }

    // Mid-loop abort at every memory op (`r3` at idx 0, `r6` at idx 2, `r8` at idx 3) on iteration
    // 1 (unmodified pinned regs) AND after 5 pinned iterations (via pointer walk into MMIO)!
    let mut jit_m = setup(true, 10_000);
    let mut ref_m = setup(false, 10_000);
    assert_eq!(jit_m.run(35), Stop::Budget);
    assert_eq!(ref_m.run(35), Stop::Budget);
    assert_same_state(&jit_m, &ref_m, "pinned abort warm");
    for &(reg, mmio) in &[(3usize, 0xcc00_0000u32), (6, 0xcc00_0004), (8, 0xcc00_0000)] {
        for m in [&mut jit_m, &mut ref_m] {
            m.cpu.pc = CODE_EA;
            m.cpu.gpr[3] = DATA_EA;
            m.cpu.gpr[6] = DATA_EA + 8;
            m.cpu.gpr[8] = DATA_EA + 16;
            m.cpu.gpr[reg] = mmio;
        }
        assert_eq!(jit_m.run(14), Stop::Budget);
        assert_eq!(ref_m.run(14), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("pinned abort reg r{reg}"));
    }

    // Multi-iteration pinned loop that runs 5 pinned iterations (modifying r5, r9 in pinned regs
    // only!) and then aborts on iteration 6 when r3 walks out of MEM1 into an unmapped page!
    let walk_prog = [
        d_form(32, 4, 3, 0),                 // [0] lwz r4, 0(r3) (aborts on iter 6!)
        xo_form(5, 5, 4, false, 266, false), // [1] add r5, r5, r4
        d_form(14, 3, 3, 4),                 // [2] addi r3, r3, 4
        d_form(14, 9, 9, 1),                 // [3] addi r9, r9, 1
        bc_rel(16, 0, -16, false),           // [4] bdnz loop
    ];
    let mut jm = make_machine(&walk_prog, true, 1);
    let mut rm = make_machine(&walk_prog, false, 1);
    for m in [&mut jm, &mut rm] {
        let spin = b_rel(0, false).to_be_bytes();
        m.write_physical(0x200, &spin).unwrap();
        m.write_physical(0x300, &spin).unwrap();
        m.cpu.msr |= ppc::MSR_ME;
        // End of MEM1 is 0x8180_0000 (24 MiB); start 24 bytes before it so 6 loads succeed
        // (1 warmup + 5 pinned JIT iters) and load #7 faults after 5 unflushed pinned iters!
        m.cpu.gpr[3] = 0x817f_ffe8;
        m.cpu.ctr = 20;
    }
    assert_eq!(jm.run(40), Stop::Budget);
    assert_eq!(rm.run(40), Stop::Budget);
    assert_same_state(&jm, &rm, "pinned multi-iter walk abort");
    assert!(jm.jit_stats().pinned_loop_iters >= 4);
    assert!(jm.jit_stats().fallbacks >= 1);
}

#[test]
fn jit_leaves_its_loop_when_a_reset_leaves_the_msr_as_it_was() {
    // Real-mode code with every bit a reset clears already clear: the reset changes only the
    // PC. The handler, entered first so that it is already compiled, counts and branches to a
    // loop; the reset arrives while the loop runs.
    const PROGRAM: [u32; 3] = [
        d_form(14, 3, 3, 1), // addi r3, r3, 1
        d_form(14, 4, 4, 2), // addi r4, r4, 2
        b_rel(-8, false),    // b loop
    ];
    const HANDLER: [u32; 3] = [
        d_form(14, 10, 10, 1),                  // addi r10, r10, 1
        x_form(31, 0, 11, 0, 23, false),        // lwzx r0, r11, r0
        b_rel(CODE_PHYS as i32 - 0x108, false), // b loop
    ];
    let setup = |jit: bool| {
        let mut m = make_machine(&PROGRAM, jit, 1);
        let handler: Vec<u8> = HANDLER.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(0x100, &handler).unwrap();
        m.cpu.msr = ppc::MSR_ME;
        m.cpu.pc = 0x100;
        m.cpu.gpr[11] = DATA_PHYS;
        m.schedule(301, crate::Event::Reset);
        m.schedule(733, crate::Event::Reset);
        m
    };
    let mut jit_m = setup(true);
    let mut ref_m = setup(false);
    for budget in [100, 150, 60, 7, 13, 400, 300] {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_eq!(
            jit_m.handler_entry.is_some(),
            ref_m.handler_entry.is_some(),
            "budget {budget}"
        );
        assert_same_state(&jit_m, &ref_m, &format!("reset, budget {budget}"));
    }
    assert_eq!(
        jit_m.cpu.gpr[10], 3,
        "the handler ran at the start and at each reset"
    );
    assert!(jit_m.jit_stats().blocks_compiled > 0);
}

#[test]
fn jit_reclaims_a_full_buffer_when_a_replacement_retired_the_only_live_block() {
    let program = [
        d_form(14, 3, 3, 1), // addi r3, r3, 1
        d_form(14, 4, 4, 2), // addi r4, r4, 2
        b_rel(-8, false),    // self-loop to offset 0
    ];
    let mut jit_m = make_machine(&program, true, 64);
    let mut ref_m = make_machine(&program, false, 64);
    // Only the loop's start gets hot enough to compile.
    assert_eq!(jit_m.run(1000), Stop::Budget);
    assert_eq!(ref_m.run(1000), Stop::Budget);
    let live = |m: &Machine| m.jit.as_deref().map_or(0, |jit| jit.ea_to_id.len());
    assert_eq!(live(&jit_m), 1);
    let compiled = jit_m.jit_stats().blocks_compiled;
    // The buffer is full, and the instruction mapping moves on to other code, so the block
    // compiles again at the same address: the replacement retires the only live block before
    // it asks for space.
    const MOVED: u32 = 0x2_0000;
    jit_m.jit_fill_code_buffer();
    let mut other = program;
    other[0] = d_form(14, 3, 3, 5);
    let other: Vec<u8> = other.iter().flat_map(|word| word.to_be_bytes()).collect();
    for m in [&mut jit_m, &mut ref_m] {
        m.write_physical(CODE_PHYS + MOVED, &other).unwrap();
        m.write_spr(529, MOVED | 2).unwrap(); // IBAT0L
        m.write_spr(528, 0x8000_0002).unwrap(); // IBAT0U: 128 KiB at 0x8000_0000
    }
    // Every address starts counting again from the loop's start, the first to compile.
    if let Some(jit) = jit_m.jit.as_deref_mut() {
        jit.hot.fill((u32::MAX, 0));
    }
    for m in [&mut jit_m, &mut ref_m] {
        m.cpu.pc = CODE_EA;
    }
    for round in 0..3 {
        assert_eq!(jit_m.run(1000), Stop::Budget);
        assert_eq!(ref_m.run(1000), Stop::Budget);
        assert_same_state(
            &jit_m,
            &ref_m,
            &format!("after the buffer filled, run {round}"),
        );
    }
    assert!(
        jit_m.jit_stats().blocks_compiled > compiled && live(&jit_m) != 0,
        "the block compiles again into the reclaimed buffer"
    );
}

#[test]
fn jit_unmaps_the_trampoline_page_when_protecting_it_fails() {
    let mut jit_m = make_machine(&[b_rel(0, false)], true, 64);
    let jit = jit_m.jit.as_deref_mut().expect("the JIT is on");
    jit.trampoline = None;
    jit.trampoline_buf.discard_all();
    jit.trampoline_buf.fail_next_rx_mprotect();
    assert!(jit.ensure_trampoline().is_none());
    assert_eq!(
        jit.trampoline_buf.chunk_count(),
        0,
        "no page is left writable"
    );
    assert!(jit.ensure_trampoline().is_some());
    assert_eq!(jit.trampoline_buf.chunk_count(), 1);
}

#[test]
fn jit_mtmsr_packs_any_limit_without_overflow() {
    use super::helpers::pack_mtmsr;
    // Lowered code reads the limit back as `(result >> 1) - 1` and the change from bit 0.
    let unpack = |packed: u64| ((packed >> 1).wrapping_sub(1), packed & 1 != 0);
    for (back, changed) in [(0, false), (5, true), (u64::MAX >> 2, true)] {
        assert_eq!(unpack(pack_mtmsr(back, changed)), (back, changed));
    }
    for back in [(u64::MAX >> 1) - 1, u64::MAX >> 1, u64::MAX - 1, u64::MAX] {
        let packed = pack_mtmsr(back, false);
        assert_ne!(packed, 0, "an accepted write never reads as refused");
        assert_eq!(unpack(packed), ((u64::MAX >> 1) - 1, false));
    }
}

#[test]
fn jit_accesses_ram_through_the_page_table_like_the_evaluator() {
    // Load, add, store and load again through three pages that only the page table maps. The
    // unaligned stores cross from page to page, and the third page is read-only, so the walk
    // ends in a DSI. R and C in the page table must come out as the evaluator leaves them.
    const TABLE: u32 = 0x0001_0000;
    const PAGED_EA: u32 = 0x7000_0002;
    let program = [
        d_form(32, 10, 3, 0),  // loop: lwz r10, 0(r3)
        d_form(14, 10, 10, 1), // addi r10, r10, 1
        d_form(36, 10, 3, 4),  // stw r10, 4(r3)
        d_form(40, 11, 3, 6),  // lhz r11, 6(r3)
        d_form(14, 3, 3, 8),   // addi r3, r3, 8
        b_rel(-20, false),     // b loop
    ];
    let setup = |jit: bool| {
        let mut m = make_machine(&program, jit, 1);
        m.write_spr(25, TABLE).unwrap();
        m.cpu.sr[7] = 0x2000_0123;
        for (page, physical, pp) in [
            (0u32, 0x2_0000u32, 2u32),
            (1, 0x3_0000, 2),
            (2, 0x4_0000, 3),
        ] {
            let pte = TABLE | (((0x123 ^ page) & 0x3ff) << 6);
            let upper = 0x8000_0000u32 | (0x123 << 7);
            m.write_physical(pte, &upper.to_be_bytes()).unwrap();
            m.write_physical(pte + 4, &(physical | pp).to_be_bytes())
                .unwrap();
        }
        m.write_physical(0x300, &b_rel(0, false).to_be_bytes())
            .unwrap();
        m.cpu.gpr[3] = PAGED_EA;
        m
    };
    let mut jit_m = setup(true);
    let mut ref_m = setup(false);
    for budget in [1, 7, 500, 3000, 4000] {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("paged data budget {budget}"));
        assert!(jit_m.mem1 == ref_m.mem1, "paged data budget {budget}: RAM");
    }
    // The store that crosses into the read-only page faults at its own address.
    assert_eq!(ref_m.cpu.spr[19], 0x7000_1ffe);
    let stats = jit_m.jit_stats();
    // All but the first access to a page and those that cross out of one skip the helper.
    assert!(stats.mem_load_direct > 1000, "{stats:?}");
    assert!(stats.mem_store_direct > 500, "{stats:?}");
    assert!(stats.mem_load_slow_ok < 20, "{stats:?}");
    assert!(stats.mem_store_slow_ok < 20, "{stats:?}");
    assert!(stats.mem_store_abort < 10);
}

#[test]
fn jit_blocks_look_pages_up_inline_only_while_a_page_table_is_set() {
    // The same loop loads and stores first through a BAT, then through a page once SDR1 is
    // set, then through the BAT again after SDR1 is cleared, and through the page once more.
    const TABLE: u32 = 0x0001_0000;
    const PAGED_EA: u32 = 0x7000_0000;
    let program = [
        d_form(32, 10, 3, 0),  // loop: lwz r10, 0(r3)
        d_form(14, 10, 10, 1), // addi r10, r10, 1
        d_form(36, 10, 3, 0),  // stw r10, 0(r3)
        b_rel(-12, false),     // b loop
    ];
    let setup = |jit: bool| {
        let mut m = make_machine(&program, jit, 1);
        m.cpu.sr[7] = 0x2000_0123;
        let pte = TABLE | (0x123 << 6);
        m.write_physical(pte, &(0x8000_0000u32 | (0x123 << 7)).to_be_bytes())
            .unwrap();
        m.write_physical(pte + 4, &0x2_0002u32.to_be_bytes())
            .unwrap();
        m
    };
    let mut jit_m = setup(true);
    let mut ref_m = setup(false);
    let code_size = |m: &Machine| {
        let stats = m.jit_stats();
        (stats.blocks_compiled, stats.code_bytes_compiled)
    };
    let mut sizes = Vec::new();
    for (round, (sdr1, address)) in [
        (0, 0x8003_0000),
        (TABLE, PAGED_EA),
        (0, 0x8003_0000),
        (TABLE, PAGED_EA),
    ]
    .into_iter()
    .enumerate()
    {
        for m in [&mut jit_m, &mut ref_m] {
            m.write_spr(25, sdr1).unwrap();
            m.cpu.gpr[3] = address;
        }
        let before = (code_size(&jit_m), jit_m.jit_stats().mem_store_direct);
        assert_eq!(jit_m.run(4000), Stop::Budget);
        assert_eq!(ref_m.run(4000), Stop::Budget);
        assert_same_state(&jit_m, &ref_m, &format!("round {round}"));
        assert!(jit_m.mem1 == ref_m.mem1, "round {round}: RAM");
        let after = (code_size(&jit_m), jit_m.jit_stats().mem_store_direct);
        assert!(after.1 - before.1 > 800, "round {round}: stores go direct");
        sizes.push(after.0.0 - before.0.0);
        if after.0.0 > before.0.0 {
            sizes.push(((after.0.1 - before.0.1) / (after.0.0 - before.0.0)) as _);
        }
    }
    // Setting SDR1 drops the plain blocks; clearing it keeps those with the lookup, which
    // serve the BAT as well. The second start of the table drops everything again.
    let [first, plain, second, paged, 0, third, again] = sizes[..] else {
        panic!("{sizes:?}");
    };
    assert!(first > 0 && second > 0 && third > 0, "{sizes:?}");
    assert!(plain < paged && paged == again, "{sizes:?}");
}

#[test]
fn jit_moves_paired_singles_through_the_page_table_like_the_evaluator() {
    // Float and scaled 16-bit pairs, loaded and stored through pages that only the page table
    // maps. Every third load crosses into the next page, and the third page is read-only, so
    // the walk ends in a DSI. With `gather` the stores to one block of the first page may go
    // to the write gather pipe, which the evaluator decides.
    const TABLE: u32 = 0x0001_0000;
    const PAGED_EA: u32 = 0x7000_0004;
    fn psq_form(op: u32, fr: u32, ra: u32, w: u32, i: u32, d: i16) -> u32 {
        (op << 26) | (fr << 21) | (ra << 16) | (w << 15) | (i << 12) | ((d as u16) as u32 & 0xfff)
    }
    let program = [
        psq_form(56, 1, 3, 0, 0, 0),  // loop: psq_l f1, 0(r3), 0, qr0
        psq_form(56, 2, 3, 0, 1, 2),  // psq_l f2, 2(r3), 0, qr1
        psq_form(60, 2, 3, 0, 0, 8),  // psq_st f2, 8(r3), 0, qr0
        psq_form(60, 1, 3, 1, 1, 16), // psq_st f1, 16(r3), 1, qr1
        psq_form(60, 2, 3, 0, 1, 18), // psq_st f2, 18(r3), 0, qr1
        d_form(14, 3, 3, 8),          // addi r3, r3, 8
        b_rel(-24, false),            // b loop
    ];
    for gather in [false, true] {
        let setup = |jit: bool| {
            let mut m = make_machine(&program, jit, 1);
            m.cpu.msr |= ppc::MSR_FP;
            m.cpu.spr[920] = ppc::HID2_PSE;
            if gather {
                m.cpu.spr[920] |= 1 << 30;
                m.cpu.spr[921] = 0x2_0100;
            }
            m.cpu.spr[913] = 0x0407_0407;
            m.write_spr(25, TABLE).unwrap();
            m.cpu.sr[7] = 0x2000_0123;
            for (page, physical, pp) in [
                (0u32, 0x2_0000u32, 2u32),
                (1, 0x3_0000, 2),
                (2, 0x4_0000, 3),
            ] {
                let pte = TABLE | (((0x123 ^ page) & 0x3ff) << 6);
                let upper = 0x8000_0000u32 | (0x123 << 7);
                m.write_physical(pte, &upper.to_be_bytes()).unwrap();
                m.write_physical(pte + 4, &(physical | pp).to_be_bytes())
                    .unwrap();
                let floats: Vec<u8> = (0..1024u32)
                    .flat_map(|i| ((page * 1024 + i) as f32 * 0.37 - 300.0).to_be_bytes())
                    .collect();
                m.write_physical(physical, &floats).unwrap();
            }
            m.write_physical(0x300, &b_rel(0, false).to_be_bytes())
                .unwrap();
            m.cpu.gpr[3] = PAGED_EA;
            m
        };
        let mut jit_m = setup(true);
        let mut ref_m = setup(false);
        for budget in [1, 9, 500, 3000, 6000] {
            assert_eq!(jit_m.run(budget), Stop::Budget);
            assert_eq!(ref_m.run(budget), Stop::Budget);
            let label = format!("paged pairs gather={gather} budget {budget}");
            assert_same_state(&jit_m, &ref_m, &label);
            assert!(jit_m.mem1 == ref_m.mem1, "{label}: RAM");
        }
        // A store into the read-only page faults at its own address.
        assert_eq!(ref_m.cpu.spr[19] & !0xfff, 0x7000_2000);
        let stats = jit_m.jit_stats();
        // With write gathering on, stores may join a block and go to the helper.
        assert!(gather || stats.op_psq_ok < 100, "{}", stats.op_psq_ok);
        assert!(stats.op_psq_abort < 60, "{}", stats.op_psq_abort);
    }
}

#[test]
fn jit_stores_to_the_graphics_port_like_the_evaluator() {
    // Every store width and paired-single format to the port, 41 bytes a round, so the store
    // that completes a gather block falls on each instruction and at each split in turn. With
    // `reserved` a reservation is held on the port's granule, which its first store clears.
    struct Silent;
    impl crate::Host for Silent {}
    fn psq_form(op: u32, fr: u32, ra: u32, w: u32, i: u32, d: i16) -> u32 {
        (op << 26) | (fr << 21) | (ra << 16) | (w << 15) | (i << 12) | ((d as u16) as u32 & 0xfff)
    }
    let program = [
        d_form(38, 10, 3, 0),        // loop: stb r10, 0(r3)
        d_form(44, 10, 3, 0),        // sth r10, 0(r3)
        d_form(36, 10, 3, 0),        // stw r10, 0(r3)
        d_form(52, 1, 3, 0),         // stfs f1, 0(r3)
        d_form(54, 1, 3, 0),         // stfd f1, 0(r3)
        psq_form(60, 1, 3, 0, 0, 0), // psq_st f1, 0(r3), 0, qr0
        psq_form(60, 1, 3, 1, 0, 0), // psq_st f1, 0(r3), 1, qr0
        psq_form(60, 1, 3, 0, 1, 0), // psq_st f1, 0(r3), 0, qr1 (s16 pair)
        psq_form(60, 1, 3, 1, 1, 0), // psq_st f1, 0(r3), 1, qr1
        psq_form(60, 1, 3, 0, 2, 0), // psq_st f1, 0(r3), 0, qr2 (u8 pair)
        psq_form(60, 1, 3, 1, 2, 0), // psq_st f1, 0(r3), 1, qr2
        d_form(38, 10, 3, 5),        // stb r10, 5(r3)
        d_form(14, 10, 10, 0x123),   // addi r10, r10, 0x123
        b_rel(-52, false),           // b loop
    ];
    for reserved in [false, true] {
        let setup = |jit: bool| {
            let mut m = make_machine(&program, jit, 1);
            m.attach_gamecube(crate::HardwareConfig::default(), Vec::new(), None, Silent);
            for (offset, value) in [(12, 0x2_0000u32), (16, 0x2_ffe0), (20, 0x2_0000)] {
                m.store(ppc::Store {
                    access: ppc::Access {
                        address: 0xcc00_3000 + offset,
                        width: 4,
                    },
                    value: value.into(),
                })
                .unwrap();
            }
            m.cpu.spr[920] = ppc::HID2_PSE;
            m.cpu.spr[913] = 0x0407_0407;
            m.cpu.spr[914] = 0x0004_0004;
            m.cpu.gpr[3] = 0xcc00_8000;
            m.cpu.gpr[10] = 0x8765_4321;
            m.cpu.fpr[1] = [77.25f64.to_bits(), (-3.5f64).to_bits()];
            if reserved {
                m.reserve(0xcc00_8000).unwrap();
            }
            m
        };
        let mut jit_m = setup(true);
        let mut ref_m = setup(false);
        for budget in [1, 13, 100, 777, 6000] {
            assert_eq!(jit_m.run(budget), Stop::Budget);
            assert_eq!(ref_m.run(budget), Stop::Budget);
            let label = format!("port stores reserved={reserved} budget {budget}");
            assert_same_state(&jit_m, &ref_m, &label);
            assert_eq!(jit_m.fifo_bytes(), ref_m.fifo_bytes(), "{label}: bytes");
            assert_eq!(jit_m.reservation, ref_m.reservation, "{label}: reservation");
            assert!(jit_m.mem1 == ref_m.mem1, "{label}: RAM");
        }
        assert!(ref_m.ram(0x2_0000, 0x1000).unwrap().iter().any(|&b| b != 0));
        let stats = jit_m.jit_stats();
        // Play code appends in place whatever does not complete a block, so few stores call.
        let calls = stats.mem_store_port;
        let in_place = cfg!(feature = "play-layout") && !reserved;
        assert!(
            if in_place {
                calls < 1200
            } else {
                calls > 3000 || reserved
            },
            "{calls}"
        );
    }
}

#[test]
fn a_port_store_that_changes_the_hardware_ends_the_chain() {
    // A completed gather block that changes the hardware's schedule is followed by the service
    // and the interrupt the evaluator takes there, before the next instruction. With
    // `watermark` the linked FIFO passes its high watermark every few rounds, and the handler
    // moves the mark; without it the FIFO lies outside RAM, which every block reports.
    struct Silent;
    impl crate::Host for Silent {}
    let program = [
        d_form(14, 12, 12, 7),                // loop: addi r12, r12, 7
        d_form(39, 12, 3, 4),                 // stbu r12, 4(r3)
        d_form(14, 10, 12, 0x55),             // addi r10, r12, 0x55
        d_form(37, 10, 3, 4),                 // stwu r10, 4(r3)
        d_form(53, 1, 3, 4),                  // stfsu f1, 4(r3)
        d_form(14, 11, 10, 1),                // addi r11, r10, 1
        d_form(55, 1, 3, 4),                  // stfdu f1, 4(r3)
        61 << 26 | 1 << 21 | 3 << 16 | 0xff0, // psq_stu f1, -16(r3), 0, qr0
        d_form(44, 11, 3, 0),                 // sth r11, 0(r3)
        d_form(14, 13, 11, 1),                // addi r13, r11, 1
        b_rel(-40, false),                    // b loop
    ];
    let handler = [
        d_form(14, 20, 20, 1),              // addi r20, r20, 1
        x_form(31, 21, 26, 0, 339, false),  // mfspr r21, SRR0
        x_form(31, 22, 22, 21, 266, false), // add r22, r22, r21
        d_form(14, 26, 26, 0x140),          // addi r26, r26, 0x140
        d_form(44, 26, 25, 0x28),           // sth r26, 0x28(r25): the high watermark
        0x4c00_0064,                        // rfi
    ];
    for watermark in [false, true] {
        let setup = |jit: bool| {
            let mut m = make_machine(&program, jit, 1);
            m.attach_gamecube(crate::HardwareConfig::default(), Vec::new(), None, Silent);
            for (at, word) in handler.iter().enumerate() {
                m.write_physical(0x500 + 4 * at as u32, &word.to_be_bytes())
                    .unwrap();
            }
            let base = if watermark { 0x2_0000u32 } else { 0x0300_0000 };
            let mut registers = vec![
                (0xcc00_300c, 4, base),
                (0xcc00_3010, 4, base + 0xffe0),
                (0xcc00_3014, 4, base),
            ];
            if watermark {
                registers.extend([
                    (0xcc00_3004, 4, 0x800),  // PI mask: the command processor
                    (0xcc00_0022, 2, 2),      // base, high half
                    (0xcc00_0024, 2, 0xffe0), // end
                    (0xcc00_0026, 2, 2),
                    (0xcc00_0028, 2, 0x100), // high watermark
                    (0xcc00_0036, 2, 2),     // write pointer
                    (0xcc00_0002, 2, 0x14),  // linked, overflow interrupt on
                ]);
            }
            for (address, width, value) in registers {
                m.store(ppc::Store {
                    access: ppc::Access { address, width },
                    value: value.into(),
                })
                .unwrap();
            }
            m.cpu.msr |= ppc::MSR_EE;
            m.cpu.spr[920] = ppc::HID2_PSE;
            m.cpu.gpr[3] = 0xcc00_8000;
            m.cpu.gpr[25] = 0x0c00_0000;
            m.cpu.gpr[26] = 0x100;
            m.cpu.fpr[1] = [77.25f64.to_bits(), (-3.5f64).to_bits()];
            m
        };
        let mut jit_m = setup(true);
        let mut ref_m = setup(false);
        for budget in [1, 13, 100, 777, 6000] {
            assert_eq!(jit_m.run(budget), Stop::Budget);
            assert_eq!(ref_m.run(budget), Stop::Budget);
            let label = format!("port exits watermark={watermark} budget {budget}");
            assert_same_state(&jit_m, &ref_m, &label);
            assert_eq!(jit_m.fifo_bytes(), ref_m.fifo_bytes(), "{label}: bytes");
            assert!(jit_m.mem1 == ref_m.mem1, "{label}: RAM");
        }
        assert_eq!(ref_m.cpu.gpr[20] > 20, watermark, "{}", ref_m.cpu.gpr[20]);
        let stats = jit_m.jit_stats();
        assert!(jit_m.fifo_bytes() > 10_000);
        // The only stores left to the evaluator are the handler's, to the watermark. Each may
        // count twice, for the block it is in and for one that starts at it.
        let interrupts = u64::from(jit_m.cpu.gpr[20]);
        assert!(stats.mem_store_abort <= 2 * interrupts + 5, "{stats:?}");
    }
}

/// Every width and kind of load and store, from `r3` on over some 16 KiB in steps of 8 bytes.
const EVERY_ACCESS: [u32; 27] = [
    d_form(14, 4, 4, 0x3b),                           // loop: addi r4, r4, 0x3b
    21 << 26 | 4 << 21 | 5 << 16 | 18 << 6 | 28 << 1, // rlwinm r5, r4, 0, 18, 28
    x_form(31, 5, 3, 5, 266, false),                  // add r5, r3, r5
    d_form(38, 4, 5, 3),                              // stb r4, 3(r5)
    d_form(44, 4, 5, 6),                              // sth r4, 6(r5)
    d_form(36, 4, 5, 8),                              // stw r4, 8(r5)
    x_form(31, 4, 0, 5, 918, false),                  // sthbrx r4, 0, r5
    x_form(31, 4, 0, 5, 662, false),                  // stwbrx r4, 0, r5
    d_form(32, 6, 5, 6),                              // lwz r6, 6(r5)
    d_form(42, 7, 5, 6),                              // lha r7, 6(r5)
    d_form(34, 8, 5, 3),                              // lbz r8, 3(r5)
    x_form(31, 9, 0, 5, 534, false),                  // lwbrx r9, 0, r5
    x_form(31, 10, 0, 5, 790, false),                 // lhbrx r10, 0, r5
    d_form(52, 1, 5, 4),                              // stfs f1, 4(r5)
    d_form(48, 2, 5, 4),                              // lfs f2, 4(r5)
    d_form(54, 2, 5, 8),                              // stfd f2, 8(r5)
    d_form(50, 3, 5, 8),                              // lfd f3, 8(r5)
    60 << 26 | 1 << 21 | 5 << 16,                     // psq_st f1, 0(r5), 0, qr0
    56 << 26 | 4 << 21 | 5 << 16,                     // psq_l f4, 0(r5), 0, qr0
    60 << 26 | 1 << 21 | 5 << 16 | 1 << 12 | 0xffa,   // psq_st f1, -6(r5), 0, qr1
    56 << 26 | 5 << 21 | 5 << 16 | 1 << 12 | 0xffa,   // psq_l f5, -6(r5), 0, qr1
    x_form(31, 11, 11, 6, 266, false),                // add r11, r11, r6
    x_form(31, 11, 11, 7, 266, false),                // add r11, r11, r7
    x_form(31, 11, 11, 8, 266, false),                // add r11, r11, r8
    x_form(31, 11, 11, 9, 266, false),                // add r11, r11, r9
    x_form(31, 11, 11, 10, 266, false),               // add r11, r11, r10
    b_rel(-104, false),                               // b loop
];

#[test]
fn jit_uses_the_locked_cache_like_the_evaluator() {
    // Every width and kind of load and store there, over its whole length and past its end,
    // while a reservation, the cache's enable bit and a BAT that puts RAM in its place come and
    // go between runs.
    let program = EVERY_ACCESS;
    let setup = |jit: bool| {
        let mut m = make_machine(&program, jit, 1);
        m.cpu.gpr[3] = 0xe000_0010;
        m.cpu.fpr[1] = [77.25f64.to_bits(), (-3.5f64).to_bits()];
        m.cpu.spr[920] = ppc::HID2_PSE | ppc::HID2_LCE;
        m.cpu.spr[913] = 0x0407_0407;
        // An access past the end faults; the handler moves its base back and repeats it.
        for (at, word) in [d_form(14, 5, 5, -0x100), 0x4c00_0064].iter().enumerate() {
            m.write_physical(0x300 + 4 * at as u32, &word.to_be_bytes())
                .unwrap();
        }
        // A data BAT for the cache's addresses, which the cache takes before RAM does.
        m.cpu.spr[542] = 0xe000_0002;
        m.cpu.spr[543] = 0x0010_0002;
        m.dbat_valid = false;
        m
    };
    let mut jit_m = setup(true);
    let mut ref_m = setup(false);
    let mut in_place = 0;
    for round in 0..24 {
        for m in [&mut jit_m, &mut ref_m] {
            m.reservation = None;
            m.cpu.spr[920] = ppc::HID2_PSE | ppc::HID2_LCE;
            match round % 6 {
                2 => m.reserve(0xe000_0040).unwrap(),
                4 => m.cpu.spr[920] = ppc::HID2_PSE,
                _ => {}
            }
            m.dbat_valid = false;
            m.sync_dbat_table();
        }
        let calls = |m: &Machine| {
            let stats = m.jit_stats();
            stats.mem_load_slow_ok + stats.mem_store_slow_ok + stats.mem_float_ok + stats.op_psq_ok
        };
        let before = (calls(&jit_m), jit_m.jit_stats().instructions_executed);
        for budget in [7, 100, 3000] {
            assert_eq!(jit_m.run(budget), Stop::Budget);
            assert_eq!(ref_m.run(budget), Stop::Budget);
            let label = format!("locked cache round {round} budget {budget}");
            assert_same_state(&jit_m, &ref_m, &label);
            assert!(jit_m.locked == ref_m.locked, "{label}: locked cache");
            assert!(jit_m.mem1 == ref_m.mem1, "{label}: RAM");
            assert_eq!(jit_m.reservation, ref_m.reservation, "{label}: reservation");
        }
        // Some 2000 accesses a round.
        assert!(jit_m.jit_stats().instructions_executed - before.1 > 2800);
        assert!(matches!(jit_m.cpu.pc, CODE_EA..=0x8000_ffff | 0x300..=0x304));
        in_place += u32::from(calls(&jit_m) - before.0 < 300);
    }
    assert!(jit_m.locked.iter().any(|&b| b != 0));
    if cfg!(feature = "play-layout") {
        assert!(in_place > 8, "{in_place}");
    }
}

#[test]
fn jit_uses_mem2_like_the_evaluator() {
    const WATCHED: usize = 0x2000;
    let setup = |jit: bool| {
        let mut m = Machine::new(Config::new(Profile::Wii), NullBus);
        m.map_boot_memory();
        let bytes: Vec<u8> = EVERY_ACCESS.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(CODE_PHYS, &bytes).unwrap();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_FP;
        m.cpu.pc = CODE_EA;
        m.set_jit(jit);
        m.set_jit_threshold(1);
        m.cpu.fpr[1] = [77.25f64.to_bits(), (-3.5f64).to_bits()];
        m.cpu.spr[920] = ppc::HID2_PSE;
        m.cpu.spr[913] = 0x0407_0407;
        // The 52 MiB of MEM2 that titles map, cached and uncached, in blocks of 32, 16 and 4.
        for (index, spr) in [540, 542, 568, 570, 572, 574].into_iter().enumerate() {
            let (block, length) =
                [(0, 0x3ff), (0x0200_0000, 0x1ff), (0x0300_0000, 0x7f)][index / 2];
            let (mirror, attributes) = [(0x9000_0000, 0x02), (0xd000_0000, 0x2a)][index % 2];
            m.cpu.spr[spr] = mirror + block + length;
            m.cpu.spr[spr + 1] = 0x1000_0000 + block + attributes;
        }
        // An access past them faults; the handler moves its base back and repeats it.
        for (at, word) in [d_form(14, 5, 5, -0x2000), 0x4c00_0064].iter().enumerate() {
            m.write_physical(0x300 + 4 * at as u32, &word.to_be_bytes())
                .unwrap();
        }
        m.dbat_valid = false;
        m.sync_dbat_table();
        assert_eq!(m.fast_mem_mask & 15, 15);
        // One watched block, near the place that every round passes.
        m.watched2 = std::rc::Rc::new(std::array::from_fn(|_| 0u64.into()));
        m.watched2[WATCHED >> 11].set(1 << (WATCHED >> 5 & 63));
        m.refresh_region_pointers();
        m
    };
    let mut jit_m = setup(true);
    let mut ref_m = setup(false);
    // The start, the uncached mirror, and the end.
    for (place, base) in [0x9000_0010, 0xd000_0010, 0x933f_e000u32]
        .iter()
        .enumerate()
    {
        for kind in 0..5 {
            for m in [&mut jit_m, &mut ref_m] {
                m.cpu.gpr[3] = *base;
                m.reservation = None;
                m.test_pending_copies = matches!(kind, 1 | 2);
                for line in m.copy_lines.iter() {
                    line.set(0);
                }
                if kind == 2 {
                    for line in &m.copy_lines[crate::gfx::output::MEM1_COPY_LINES..] {
                        line.set(1);
                    }
                }
                if kind == 3 {
                    m.reserve(0x9000_0040).unwrap();
                }
                if kind == 4 && place == 2 {
                    m.enable_test_dsp_dirty();
                    m.refresh_region_pointers();
                }
                m.update_fast_mem_mask();
            }
            let calls = |m: &Machine| {
                let s = m.jit_stats();
                s.mem_load_slow_ok + s.mem_store_slow_ok + s.mem_float_ok + s.op_psq_ok
            };
            let before = jit_m.jit_stats();
            let calls_before = calls(&jit_m);
            for budget in [7, 100, 9000] {
                let label = format!("MEM2 at {base:#x}, kind {kind}, budget {budget}");
                assert_eq!(jit_m.run(budget), Stop::Budget, "{label}");
                assert_eq!(ref_m.run(budget), Stop::Budget, "{label}");
                assert_same_state(&jit_m, &ref_m, &label);
                assert!(jit_m.mem2 == ref_m.mem2, "{label}: MEM2");
                assert!(jit_m.mem1 == ref_m.mem1, "{label}: MEM1");
                assert_eq!(jit_m.reservation, ref_m.reservation, "{label}: reservation");
            }
            // Some 6000 accesses.
            let stats = jit_m.jit_stats();
            let ran = stats.instructions_executed - before.instructions_executed;
            assert!(ran > 7000, "place {place}, kind {kind}: {ran} instructions");
            let calls = calls(&jit_m) - calls_before;
            match (place, kind) {
                (0 | 1, 0 | 1) => {
                    assert!(calls < 300, "place {place}, kind {kind}: {calls} calls");
                    // Those to the watched block.
                    assert!(calls > 0);
                }
                (0 | 1, 2) => assert!(calls > 2000, "marked lines: {calls} calls"),
                // The stores in place would not tell the DSP worker.
                (2, 4) => assert!(calls > 2000, "with a DSP worker: {calls} calls"),
                _ => {}
            }
        }
    }
    assert!(jit_m.mem2[..0x4000].iter().any(|&b| b != 0));
    assert!(jit_m.mem2[0x033f_ff00..0x0340_0000].iter().any(|&b| b != 0));
}

#[test]
fn a_gather_block_completed_in_jit_code_starts_its_work_at_the_stores_cycle() {
    // Each round sends one block with a draw-done command through a linked, reading FIFO. Its
    // interrupt comes a fixed time after the store that completes the block, so where it is
    // taken shows the cycle that store was given.
    struct Silent;
    impl crate::Host for Silent {}
    let store = |op, register| d_form(op, register, 3, 0);
    let program = [
        d_form(14, 12, 12, 1), // loop: addi r12, r12, 1
        store(38, 7),          // stb r7, 0(r3): load a pixel register
        store(36, 8),          // stw r8, 0(r3): draw done
        store(38, 9),          // stb r9, 0(r3): from here on, no operation
        store(44, 9),          // sth r9, 0(r3)
        store(36, 9),          // stw r9, 0(r3)
        d_form(14, 13, 13, 3), // addi r13, r13, 3
        store(54, 1),          // stfd f1, 0(r3)
        store(54, 1),          // stfd f1, 0(r3)
        store(36, 9),          // stw r9, 0(r3): completes the block
        d_form(14, 14, 14, 5), // addi r14, r14, 5
        d_form(14, 15, 15, 7), // addi r15, r15, 7
        b_rel(-48, false),     // b loop
    ];
    let handler = [
        d_form(14, 20, 20, 1),              // addi r20, r20, 1
        x_form(31, 21, 26, 0, 339, false),  // mfspr r21, SRR0
        x_form(31, 22, 22, 21, 266, false), // add r22, r22, r21
        d_form(44, 24, 25, 0x100a),         // sth r24, 0x100a(r25): acknowledge
        0x4c00_0064,                        // rfi
    ];
    let setup = |jit: bool| {
        let mut m = make_machine(&program, jit, 1);
        m.attach_gamecube(crate::HardwareConfig::default(), Vec::new(), None, Silent);
        for (at, word) in handler.iter().enumerate() {
            m.write_physical(0x500 + 4 * at as u32, &word.to_be_bytes())
                .unwrap();
        }
        for (address, width, value) in [
            (0xcc00_300c, 4, 0x2_0000),
            (0xcc00_3010, 4, 0x2_ffe0),
            (0xcc00_3014, 4, 0x2_0000),
            (0xcc00_3004, 4, 0x400),  // PI mask: pixel engine finish
            (0xcc00_100a, 2, 2),      // its interrupt on
            (0xcc00_0022, 2, 2),      // base, high half
            (0xcc00_0024, 2, 0xffe0), // end
            (0xcc00_0026, 2, 2),
            (0xcc00_0036, 2, 2),    // write pointer
            (0xcc00_003a, 2, 2),    // read pointer
            (0xcc00_0002, 2, 0x11), // linked, reading
        ] {
            m.store(ppc::Store {
                access: ppc::Access { address, width },
                value,
            })
            .unwrap();
        }
        m.cpu.msr |= ppc::MSR_EE;
        m.cpu.gpr[3] = 0xcc00_8000;
        m.cpu.gpr[7] = 0x61;
        m.cpu.gpr[8] = 0x4500_0002;
        m.cpu.gpr[24] = 0xa;
        m.cpu.gpr[25] = 0x0c00_0000;
        m
    };
    let mut jit_m = setup(true);
    let mut ref_m = setup(false);
    for budget in [1, 13, 100, 777, 6000, 60_000] {
        assert_eq!(jit_m.run(budget), Stop::Budget);
        assert_eq!(ref_m.run(budget), Stop::Budget);
        let label = format!("draw done budget {budget}");
        assert_same_state(&jit_m, &ref_m, &label);
        assert_eq!(
            jit_m.hardware_due, ref_m.hardware_due,
            "{label}: next event"
        );
        assert!(jit_m.mem1 == ref_m.mem1, "{label}: RAM");
    }
    assert!(ref_m.cpu.gpr[20] > 20, "{}", ref_m.cpu.gpr[20]);
}

#[test]
fn jit_direct_pages_follow_the_tlb_and_the_bats() {
    // Two pages that share a data TLB entry and a third that does not, read and written by
    // compiled code while the page table, the BATs, the segment and the gather address change
    // under it. RAM includes the page table, so a skipped R or C update shows, and every page
    // starts with its own data, so an access to the wrong one does. With `reuse` the block is
    // also retired at each change and comes back with the same code.
    const TABLE: u32 = 0x0001_0000;
    const OTHER: u32 = 0x100;
    let program = [
        d_form(32, 10, 3, 0),  // loop: lwz r10, 0(r3)
        d_form(14, 10, 10, 1), // addi r10, r10, 1
        d_form(36, 10, 3, 4),  // stw r10, 4(r3)
        d_form(32, 11, 4, 0),  // lwz r11, 0(r4)
        d_form(44, 10, 5, 8),  // sth r10, 8(r5)
        d_form(34, 12, 5, 9),  // lbz r12, 9(r5)
        d_form(36, 10, 3, 0),  // stw r10, 0(r3)
        b_rel(-28, false),     // b loop
    ];
    let pte = |page: u32| TABLE | (((0x123 ^ page) & 0x3ff) << 6);
    let map = move |m: &mut Machine, page: u32, lower: u32| {
        let upper = 0x8000_0000u32 | (0x123 << 7) | (page >> 10);
        m.write_physical(pte(page), &upper.to_be_bytes()).unwrap();
        m.write_physical(pte(page) + 4, &lower.to_be_bytes())
            .unwrap();
    };
    let setup = |jit: bool| {
        let mut m = make_machine(&program, jit, 1);
        m.write_spr(25, TABLE).unwrap();
        m.cpu.sr[7] = 0x2000_0123;
        map(&mut m, 0, 0x2_0002);
        map(&mut m, 64, 0x3_0002);
        map(&mut m, 1, 0x4_0002);
        m.write_physical(0x300, &b_rel(0, false).to_be_bytes())
            .unwrap();
        for physical in [
            0x2_0000u32,
            0x3_0000,
            0x4_0000,
            0x5_0000,
            0x60_0000,
            0x60_1000,
        ] {
            let data: Vec<u8> = (0..64u32)
                .flat_map(|i| (physical * 5 + i * 0x0101).to_be_bytes())
                .collect();
            m.write_physical(physical, &data).unwrap();
        }
        // A loop that stays live, so retiring the other never empties the code buffer.
        m.write_physical(CODE_PHYS + OTHER, &b_rel(0, false).to_be_bytes())
            .unwrap();
        m.cpu.pc = CODE_EA + OTHER;
        assert_eq!(m.run(20), Stop::Budget);
        m.cpu.pc = CODE_EA;
        m.cpu.gpr[3] = 0x7000_0010;
        m.cpu.gpr[4] = 0x7004_0010;
        m.cpu.gpr[5] = 0x7000_1010;
        m
    };
    type Change = Box<dyn Fn(&mut Machine)>;
    let clear_flags = move |m: &mut Machine| {
        for page in [0, 64, 1] {
            let lower = m.ram(pte(page) + 4, 4).unwrap().to_vec();
            let lower = u32::from_be_bytes(lower.try_into().unwrap()) & !0x180;
            m.write_physical(pte(page) + 4, &lower.to_be_bytes())
                .unwrap();
        }
    };
    let changes: Vec<(&str, Change)> = vec![
        ("start", Box::new(|_| {})),
        // Without `tlbie` only the pages that share an entry are walked again.
        ("flags cleared, no tlbie", Box::new(clear_flags)),
        (
            "flags cleared, tlbie",
            Box::new(move |m| {
                clear_flags(m);
                m.flush_page_translations();
            }),
        ),
        (
            "page moved, tlbie",
            Box::new(move |m| {
                map(m, 1, 0x5_0002);
                m.flush_page_translations();
            }),
        ),
        // DBAT3 over the third page, onto other RAM, then off again.
        (
            "BAT over a page",
            Box::new(|m| {
                m.write_spr(543, 0x0060_0002).unwrap();
                m.write_spr(542, 0x7000_0003).unwrap();
            }),
        ),
        ("BAT off", Box::new(|m| m.write_spr(542, 0).unwrap())),
        ("reservation", Box::new(|m| m.reserve(0x8000_0040).unwrap())),
        (
            "read-only page, tlbie",
            Box::new(move |m| {
                map(m, 1, 0x5_0003);
                m.flush_page_translations();
            }),
        ),
    ];
    for reuse in [false, true] {
        let mut jit_m = setup(true);
        let mut ref_m = setup(false);
        for (what, change) in &changes {
            for m in [&mut jit_m, &mut ref_m] {
                change(m);
                if reuse {
                    m.invalidate(CODE_EA).unwrap();
                }
            }
            for budget in [3, 200, 1500] {
                let before = jit_m.jit_stats().mem_load_direct;
                assert_eq!(jit_m.run(budget), Stop::Budget);
                assert_eq!(ref_m.run(budget), Stop::Budget);
                assert_same_state(&jit_m, &ref_m, &format!("{what}, budget {budget}"));
                assert!(jit_m.mem1 == ref_m.mem1, "{what}, budget {budget}: RAM");
                assert!(
                    budget < 1500 || what.starts_with("read") || {
                        jit_m.jit_stats().mem_load_direct > before + 100
                    },
                    "{what}: loads stayed in the helper"
                );
            }
        }
        assert_eq!(ref_m.cpu.spr[19], 0x7000_1018);
        let reused = jit_m.jit_stats().blocks_reused;
        // Nothing is compiled before the first change, and the last one ends the loop in a DSI.
        assert_eq!(
            reused >= changes.len() as u64 - 2,
            reuse,
            "{reused} blocks reused"
        );
    }
}

#[test]
fn jit_reuses_a_retired_block_only_for_the_same_instructions() {
    // Two loops on different lines; the second stays live, so the buffer is never reset.
    const OTHER: u32 = 0x100;
    let mut program = vec![0x6000_0000; OTHER as usize / 4 + 3];
    let looped = [
        d_form(14, 3, 3, 1), // addi r3, r3, 1
        d_form(14, 4, 4, 2), // addi r4, r4, 2
        b_rel(-8, false),    // loop
    ];
    program[..3].copy_from_slice(&looped);
    program[OTHER as usize / 4..].copy_from_slice(&looped);
    let mut jit_m = make_machine(&program, true, 4);
    let mut ref_m = make_machine(&program, false, 4);
    let mut step = |word: u32, label: &str| {
        for m in [&mut jit_m, &mut ref_m] {
            m.cpu.pc = CODE_EA + OTHER;
            assert_eq!(m.run(99), Stop::Budget);
            m.compiled_store::<4>(CODE_EA, u64::from(word)).unwrap();
            m.invalidate(CODE_EA).unwrap();
            m.cpu.pc = CODE_EA;
            assert_eq!(m.run(99), Stop::Budget);
        }
        assert_same_state(&jit_m, &ref_m, label);
        let stats = jit_m.jit_stats();
        (stats.blocks_compiled, stats.blocks_reused)
    };
    assert_eq!(step(looped[0], "first"), (2, 0));
    assert_eq!(step(looped[0], "unchanged"), (2, 1));
    assert_eq!(step(d_form(14, 3, 3, 7), "changed"), (3, 1));
    assert_eq!(step(looped[0], "changed back"), (4, 1));
}

#[test]
fn jit_compiles_the_rest_of_a_block_that_an_event_splits() {
    // One long straight-line loop; every run ends inside it, so the block is always refused
    // near the end and the rest runs from the middle at the start of the next run.
    let mut program = vec![d_form(14, 3, 3, 1); 40];
    program.push(b_rel(-160, false));
    let mut jit_m = make_machine(&program, true, 4);
    let mut ref_m = make_machine(&program, false, 4);
    for round in 0..200 {
        for m in [&mut jit_m, &mut ref_m] {
            m.cpu.pc = CODE_EA;
            assert_eq!(m.run(20), Stop::Budget);
            assert_eq!(m.run(21), Stop::Budget);
        }
        assert_same_state(&jit_m, &ref_m, &format!("round {round}"));
    }
    let stats = jit_m.jit_stats();
    // The start is refused each time; the rest must not stay with the evaluator as well.
    assert!(
        stats.instructions_executed >= 180 * 21,
        "executed {}",
        stats.instructions_executed
    );
}

#[test]
fn jit_drops_branch_targets_invalidated_while_the_other_translation_mode_runs() {
    const BCTR: u32 = 0x4e80_0420;
    const HANDLER: u32 = 0x9000;
    let target = CODE_EA + 8 * 4;
    let mut program = vec![0x6000_0000; 11];
    program[..3].copy_from_slice(&[d_form(14, 3, 3, 1), mtspr(9, 10), BCTR]);
    program[8..].copy_from_slice(&[
        d_form(14, 5, 5, 11), // the instruction that changes
        d_form(14, 6, 6, 1),
        b_rel(-10 * 4, false),
    ]);
    // The same shape with instruction translation off, through its own indirect branch.
    let handler = [d_form(14, 8, 8, 1), mtspr(9, 11), BCTR];
    let setup = |jit: bool| {
        let mut m = make_machine(&program, jit, 2);
        let bytes: Vec<u8> = handler.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(HANDLER, &bytes).unwrap();
        m.cpu.gpr[10] = target;
        m.cpu.gpr[11] = HANDLER;
        m
    };
    let (mut jit_m, mut ref_m) = (setup(true), setup(false));
    let translated = jit_m.cpu.msr;
    for (round, step) in [11i16, 99, 5, 5, 42].into_iter().enumerate() {
        let hits = jit_m.jit_stats().native_indirect_hits;
        for m in [&mut jit_m, &mut ref_m] {
            assert_eq!(m.run(3000), Stop::Budget);
            let (resume, count) = (m.cpu.pc, m.cpu.ctr);
            m.cpu.msr = translated & !ppc::MSR_IR;
            m.cpu.pc = HANDLER;
            assert_eq!(m.run(3000), Stop::Budget);
            // Rewrite the other mode's branch target while this mode's table is in use.
            m.write_physical(CODE_PHYS + 8 * 4, &d_form(14, 5, 5, step).to_be_bytes())
                .unwrap();
            m.invalidate(target).unwrap();
            assert_eq!(m.run(300), Stop::Budget);
            m.cpu.msr = translated;
            m.cpu.pc = resume;
            m.cpu.ctr = count;
            assert_eq!(m.run(700), Stop::Budget);
        }
        assert_same_state(&jit_m, &ref_m, &format!("round {round}, step {step}"));
        assert!(jit_m.jit_stats().native_indirect_hits > hits + 500);
    }
}

#[test]
fn jit_compiles_rewritten_code_sooner_than_new_code() {
    // Two loops on different lines; the second stays live, so the buffer is never reset.
    const OTHER: u32 = 0x100;
    let mut program = vec![0x6000_0000; OTHER as usize / 4 + 2];
    let looped = [d_form(14, 3, 3, 1), b_rel(-4, false)];
    program[..2].copy_from_slice(&looped);
    program[OTHER as usize / 4..].copy_from_slice(&looped);
    let mut jit_m = make_machine(&program, true, 64);
    let mut ref_m = make_machine(&program, false, 64);
    let mut step = 1;
    let mut run = |pc: u32, loops: u64, label: &str| {
        step += 1;
        for m in [&mut jit_m, &mut ref_m] {
            m.cpu.pc = pc;
            assert_eq!(m.run(loops * 2), Stop::Budget);
            m.compiled_store::<4>(CODE_EA, u64::from(d_form(14, 3, 3, step)))
                .unwrap();
            m.invalidate(CODE_EA).unwrap();
        }
        assert_same_state(&jit_m, &ref_m, label);
        jit_m.jit_stats().blocks_compiled
    };
    assert_eq!(run(CODE_EA + OTHER, 40, "new code, 40 times"), 0);
    assert_eq!(run(CODE_EA + OTHER, 40, "80 times"), 1);
    assert_eq!(run(CODE_EA, 80, "new code"), 2);
    assert_eq!(run(CODE_EA, 40, "rewritten code"), 3);
}

/// Paged code for the tests below, in two pages that lie apart so that a BAT can cover the
/// second alone: a loop of linked blocks, a call and a return between the pages, and every 64
/// rounds an event that changes how the second page is mapped or what it holds.
mod paged_links {
    use super::*;

    const FIRST_EA: u32 = 0x7000_0000;
    const SECOND_EA: u32 = 0x7002_0000;
    const FIRST: u32 = 0x20_0000;
    /// Frames for the second page, each adding its own number. The last two are where an
    /// instruction BAT puts the page.
    const FRAMES: [u32; 3] = [0x22_0000, 0x24_0000, 0x26_0000];
    const STEPS: [i16; 3] = [1, 100, 1000];
    /// Two page tables that agree about the first page.
    const TABLES: [u32; 2] = [0x0001_0000, 0x0008_0000];
    const VSIDS: [u32; 2] = [0x123, 0x155];
    const BLR: u32 = 0x4e80_0020;
    const RFI: u32 = 0x4c00_0064;
    const SC: u32 = 0x4400_0002;
    const ISYNC: u32 = 0x4c00_012c;

    const fn tlbie(rb: u32) -> u32 {
        x_form(31, 0, 0, rb, 306, false)
    }
    const TLBSYNC: u32 = x_form(31, 0, 0, 0, 566, false);
    const fn mtsr(sr: u32, rs: u32) -> u32 {
        x_form(31, rs, sr, 0, 210, false)
    }
    const fn icbi(ra: u32, rb: u32) -> u32 {
        x_form(31, 0, ra, rb, 982, false)
    }
    const fn dcbz(ra: u32, rb: u32) -> u32 {
        x_form(31, 0, ra, rb, 1014, false)
    }

    fn pte_at(table: u32, vsid: u32, ea: u32) -> u32 {
        table | (((vsid ^ ((ea >> 12) & 0xffff)) & 0x3ff) << 6)
    }

    fn map(m: &mut Machine, table: u32, vsid: u32, ea: u32, lower: u32) {
        let at = pte_at(table, vsid, ea);
        let upper = 0x8000_0000 | (vsid << 7) | ((ea >> 22) & 0x3f);
        m.write_physical(at, &upper.to_be_bytes()).unwrap();
        m.write_physical(at + 4, &lower.to_be_bytes()).unwrap();
    }

    fn put(m: &mut Machine, at: u32, words: &[u32]) {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_physical(at, &bytes).unwrap();
    }

    /// `r20` and `r21` hold two values the event swaps; what they mean depends on the event.
    fn setup(jit: bool, event: &[u32], swap: [u32; 2], handler: &[u32]) -> Machine {
        let mut m = make_machine(&[], jit, 1);
        m.write_spr(25, TABLES[0]).unwrap();
        m.cpu.sr[7] = 0x2000_0000 | VSIDS[0];
        for (t, table) in TABLES.into_iter().enumerate() {
            for (v, vsid) in VSIDS.into_iter().enumerate() {
                map(&mut m, table, vsid, FIRST_EA, FIRST | 2);
                map(&mut m, table, vsid, SECOND_EA, FRAMES[(t + v) % 2] | 2);
            }
        }
        let mut main = vec![
            // round:
            d_form(14, 3, 3, 1),                             // addi r3, r3, 1
            d_form(11, 0, 3, 7),                             // cmpwi r3, 7
            bc_rel(12, 2, 8, false),                         // beq +8, a link within the page
            d_form(14, 5, 5, 3),                             // addi r5, r5, 3
            b_rel((SECOND_EA - FIRST_EA) as i32 - 16, true), // bl second
            d_form(28, 3, 6, 63),                            // andi. r6, r3, 63
            bc_rel(4, 2, -24, false),                        // bne round
            m_form(21, 20, 22, 0, 0, 31, false),             // mr r22, r20
            m_form(21, 21, 20, 0, 0, 31, false),             // mr r20, r21
            m_form(21, 22, 21, 0, 0, 31, false),             // mr r21, r22
        ];
        main.extend(event);
        let back = -4 * main.len() as i32;
        main.push(b_rel(back, false));
        put(&mut m, FIRST, &main);
        for (frame, step) in FRAMES.into_iter().zip(STEPS) {
            put(
                &mut m,
                frame,
                &[
                    d_form(14, 4, 4, step),  // addi r4, r4, step
                    d_form(11, 0, 3, 40),    // cmpwi r3, 40
                    bc_rel(12, 2, 8, false), // beq +8
                    d_form(14, 7, 7, step),  // addi r7, r7, step
                    BLR,
                ],
            );
        }
        for vector in [0x300, 0x400, 0x700] {
            put(&mut m, vector, &[b_rel(0, false)]);
        }
        put(&mut m, 0xc00, handler);
        if handler.is_empty() {
            put(&mut m, 0xc00, &[RFI]);
        }
        (m.cpu.gpr[20], m.cpu.gpr[21]) = (swap[0], swap[1]);
        m.cpu.gpr[23] = 0x8000_0000 | pte_at(TABLES[0], VSIDS[0], SECOND_EA);
        m.cpu.gpr[24] = SECOND_EA;
        m.cpu.gpr[25] = 0x8000_0000 | FRAMES[0];
        m.cpu.pc = FIRST_EA;
        m
    }

    /// Runs the program with and without the JIT and returns the JIT's machine.
    fn check(what: &str, event: &[u32], swap: [u32; 2], handler: &[u32]) -> Machine {
        let mut jit_m = setup(true, event, swap, handler);
        let mut ref_m = setup(false, event, swap, handler);
        for (step, budget) in [1, 7, 90, 1000, 333, 5000, 20_000].into_iter().enumerate() {
            assert_eq!(jit_m.run(budget), Stop::Budget);
            assert_eq!(ref_m.run(budget), Stop::Budget);
            assert_same_state(&jit_m, &ref_m, &format!("{what}, step {step}"));
            assert!(jit_m.mem1 == ref_m.mem1, "{what}, step {step}: RAM");
        }
        assert!(ref_m.cpu.gpr[3] > 1000, "{what}: the loop runs");
        let stats = jit_m.jit_stats();
        let rust = stats.successor_hits - stats.native_link_hits;
        assert!(
            stats.native_link_hits > 1000 && stats.native_indirect_hits > 200,
            "{what}: blocks are linked: {stats:?}"
        );
        assert!(
            rust * 4 < stats.native_link_hits,
            "{what}: few blocks return: {stats:?}"
        );
        jit_m
    }

    /// Both of the second page's contents ran.
    fn both(m: &Machine) {
        let r4 = m.cpu.gpr[4];
        assert!(!r4.is_multiple_of(100) && r4 > 100 * 64, "r4 = {r4}");
    }

    #[test]
    fn a_page_mapped_to_another_frame_breaks_links_into_it() {
        let frames = [FRAMES[0] | 2, FRAMES[1] | 2];
        for (what, flush) in [("tlbie", tlbie(24)), ("tlbsync", TLBSYNC)] {
            // stw r20, 4(r23) into the page table entry
            both(&check(what, &[d_form(36, 20, 23, 4), flush], frames, &[]));
        }
    }

    #[test]
    fn a_page_table_change_without_a_flush_leaves_the_old_page_in_use() {
        let frames = [FRAMES[1] | 2, FRAMES[1] | 2];
        let m = check("no flush", &[d_form(36, 20, 23, 4)], frames, &[]);
        assert!(m.cpu.gpr[4] < 100 * 64);
    }

    #[test]
    fn segment_register_and_sdr1_writes_break_links() {
        let segments = VSIDS.map(|vsid| 0x2000_0000 | vsid);
        both(&check("mtsr", &[mtsr(7, 20), ISYNC], segments, &[]));
        both(&check("SDR1", &[mtspr(25, 20), ISYNC], TABLES, &[]));
    }

    #[test]
    fn a_page_lost_and_found_again_faults_in_between() {
        // The entry becomes invalid; the ISI handler makes it valid again at the other frame.
        let handler = [
            d_form(14, 8, 8, 1),   // addi r8, r8, 1
            d_form(36, 20, 23, 4), // stw r20, 4(r23), with data translation off
            d_form(36, 27, 23, 0), // stw r27, 0(r23)
            tlbie(24),
            RFI,
        ];
        let event = [
            d_form(36, 0, 26, 0), // stw r0, 0(r26): the first word through the BAT
            tlbie(24),
        ];
        let build = |jit| {
            let mut m = setup(jit, &event, [FRAMES[0] | 2, FRAMES[1] | 2], &[]);
            put(&mut m, 0x400, &handler);
            let at = pte_at(TABLES[0], VSIDS[0], SECOND_EA);
            m.cpu.gpr[23] = at;
            m.cpu.gpr[26] = 0x8000_0000 | at;
            m.cpu.gpr[27] = 0x8000_0000 | (VSIDS[0] << 7) | ((SECOND_EA >> 22) & 0x3f);
            m
        };
        let (mut jit_m, mut ref_m) = (build(true), build(false));
        for budget in [100, 1000, 999, 20_000] {
            assert_eq!(jit_m.run(budget), Stop::Budget);
            assert_eq!(ref_m.run(budget), Stop::Budget);
            assert_same_state(&jit_m, &ref_m, &format!("lost page, budget {budget}"));
            assert!(jit_m.mem1 == ref_m.mem1);
        }
        assert!(ref_m.cpu.gpr[8] > 10, "the page was lost often");
        both(&jit_m);
    }

    #[test]
    fn an_instruction_bat_over_a_page_breaks_links_into_it() {
        // IBAT3 covers the second page alone, onto the third frame, and goes again.
        let build = |jit| {
            let mut m = setup(jit, &[mtspr(534, 20), ISYNC], [SECOND_EA | 3, 0], &[]);
            m.write_spr(535, FRAMES[2] | 2).unwrap();
            m
        };
        let (mut jit_m, mut ref_m) = (build(true), build(false));
        for budget in [100, 1000, 999, 20_000] {
            assert_eq!(jit_m.run(budget), Stop::Budget);
            assert_eq!(ref_m.run(budget), Stop::Budget);
            assert_same_state(&jit_m, &ref_m, &format!("IBAT, budget {budget}"));
        }
        let r4 = ref_m.cpu.gpr[4];
        assert!(!r4.is_multiple_of(1000) && r4 > 1000 * 64, "both ran: {r4}");
    }

    #[test]
    fn exceptions_leave_and_enter_paged_links() {
        // The handler runs in real mode with a loop of its own.
        let handler = [
            d_form(14, 9, 0, 6),     // li r9, 6
            d_form(14, 8, 8, 1),     // addi r8, r8, 1
            d_form(13, 9, 9, -1),    // addic. r9, r9, -1
            bc_rel(4, 2, -8, false), // bne -8
            RFI,
        ];
        let m = check("sc", &[SC], [0, 0], &handler);
        assert!(m.cpu.gpr[8] > 60);
    }

    #[test]
    fn a_privilege_change_that_closes_a_page_breaks_links_into_it() {
        // The second page is open to the supervisor alone. The system call switches to user
        // mode, where the next call into it faults, and the ISI handler switches back.
        let toggle = [
            mfspr(9, 27),
            d_form(26, 9, 9, 0x4000), // xori r9, r9, MSR[PR]
            mtspr(27, 9),
            d_form(14, 8, 8, 1),
            RFI,
        ];
        let build = |jit| {
            let mut m = setup(jit, &[SC], [0, 0], &toggle);
            put(&mut m, 0x400, &toggle);
            map(&mut m, TABLES[0], VSIDS[0], SECOND_EA, FRAMES[0]);
            // Ks clear and Kp set: PP 0 lets only the supervisor in.
            m
        };
        // Closed from the start, and closed once user mode has linked into the page: the
        // supervisor's way in must not open it to those links.
        for open_first in [false, true] {
            let (mut jit_m, mut ref_m) = (build(true), build(false));
            if open_first {
                for m in [&mut jit_m, &mut ref_m] {
                    map(m, TABLES[0], VSIDS[0], SECOND_EA, FRAMES[0] | 2);
                    m.flush_page_translations();
                    assert_eq!(m.run(20_000), Stop::Budget);
                    map(m, TABLES[0], VSIDS[0], SECOND_EA, FRAMES[0]);
                    m.flush_page_translations();
                }
                assert_same_state(&jit_m, &ref_m, "PR, still open");
            }
            for budget in [100, 1000, 999, 20_000] {
                assert_eq!(jit_m.run(budget), Stop::Budget);
                assert_eq!(ref_m.run(budget), Stop::Budget);
                assert_same_state(&jit_m, &ref_m, &format!("PR, budget {budget}"));
                assert!(jit_m.mem1 == ref_m.mem1);
            }
            assert!(ref_m.cpu.gpr[8] > 20);
        }
    }

    #[test]
    fn rewritten_code_in_a_linked_page_runs_after_icbi() {
        let steps = [d_form(14, 4, 4, 1), d_form(14, 4, 4, 100)];
        // stw r20, 0(r25); icbi 0, r25
        let event = [d_form(36, 20, 25, 0), icbi(0, 25), ISYNC];
        both(&check("icbi", &event, steps, &[]));
        // Without icbi the old code stays.
        let m = check("no icbi", &event[..1], [steps[1]; 2], &[]);
        assert!(m.cpu.gpr[4] < 100 * 64);
        // dcbz of the line, then the code again with another step.
        let mut event = vec![dcbz(0, 25), d_form(36, 20, 25, 0)];
        for (at, word) in [
            (4, d_form(11, 0, 3, 40)),
            (8, bc_rel(12, 2, 8, false)),
            (12, d_form(14, 7, 7, 5)),
            (16, BLR),
        ] {
            event.extend([
                d_form(15, 10, 0, (word >> 16) as i16), // lis r10
                d_form(24, 10, 10, word as i16),        // ori r10, r10
                d_form(36, 10, 25, at),                 // stw r10, at(r25)
            ]);
        }
        event.extend([icbi(0, 25), ISYNC]);
        both(&check("dcbz", &event, steps, &[]));
    }

    #[test]
    fn links_end_with_a_loaded_state() {
        let mut jit_m = setup(true, &[], [0, 0], &[]);
        let mut ref_m = setup(false, &[], [0, 0], &[]);
        for m in [&mut jit_m, &mut ref_m] {
            let hardware = crate::HardwareConfig::default();
            m.attach_gamecube(hardware, vec![], None, crate::hw::SilentHost);
            assert_eq!(m.run(5000), Stop::Budget);
        }
        let states = [jit_m.save_state().unwrap(), ref_m.save_state().unwrap()];
        for (m, state) in [&mut jit_m, &mut ref_m].into_iter().zip(&states) {
            map(m, TABLES[0], VSIDS[0], SECOND_EA, FRAMES[1] | 2);
            m.flush_page_translations();
            assert_eq!(m.run(5000), Stop::Budget);
            assert!(m.cpu.gpr[4] > 100 * 64);
            m.restore_state(state).unwrap();
            assert_eq!(m.run(5000), Stop::Budget);
            assert!(m.cpu.gpr[4] < 100 * 64);
        }
        assert_same_state(&jit_m, &ref_m, "after the state load");
    }

    #[test]
    fn two_pages_that_share_an_entry_take_turns() {
        // The second page's address shares its TLB entry with the first's, and R is cleared in
        // the page table without a flush: each entry of a page walks the table again.
        let far = FIRST_EA + 0x40_0000;
        let build = |jit| {
            let mut m = setup(jit, &[], [0, 0], &[]);
            map(&mut m, TABLES[0], VSIDS[0], far, FRAMES[0] | 2);
            let mut call = [0u8; 4];
            call.copy_from_slice(&b_rel((far - FIRST_EA) as i32 - 16, true).to_be_bytes());
            m.write_physical(FIRST + 16, &call).unwrap();
            m
        };
        let (mut jit_m, mut ref_m) = (build(true), build(false));
        for budget in [50, 900, 1000, 1001] {
            for m in [&mut jit_m, &mut ref_m] {
                assert_eq!(m.run(budget), Stop::Budget);
            }
            assert_same_state(&jit_m, &ref_m, &format!("shared, budget {budget}"));
            assert!(jit_m.mem1 == ref_m.mem1, "budget {budget}: R bits");
            for m in [&mut jit_m, &mut ref_m] {
                map(m, TABLES[0], VSIDS[0], FIRST_EA, FIRST | 2);
                map(m, TABLES[0], VSIDS[0], far, FRAMES[0] | 2);
            }
        }
    }
}

/// Inline float operations against the evaluator: `Cpu` equality covers every register, CR and
/// FPSCR.
mod inline_floats {
    use super::*;

    const NI: u32 = 4;
    /// FX and XX, as in any game after its first rounded result.
    const USUAL: u32 = 0x8200_0000;

    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u32) -> u32 {
            (self.next() >> 20) as u32 % n
        }

        fn pick<T: Copy>(&mut self, from: &[T]) -> T {
            from[self.below(from.len() as u32) as usize]
        }

        /// A register half: what games compute with, and everything that is hard to round.
        fn operand(&mut self) -> u64 {
            const SPECIAL: [u64; 26] = [
                0,
                0x3ff0_0000_0000_0000, // 1
                0x3fe0_0000_0000_0000, // 0.5
                0x4008_0000_0000_0000, // 3
                0x7ff0_0000_0000_0000, // infinity
                0x7ff8_0000_0000_0000, // quiet NaN
                0x7ff8_1234_5678_9abc,
                0x7ff0_0000_0000_0001, // signaling NaN
                0x7ff4_dead_beef_0001,
                0x0000_0000_0000_0001, // binary64 subnormals
                0x000f_ffff_ffff_ffff,
                0x0010_0000_0000_0000,
                0x7fef_ffff_ffff_ffff, // binary64 maximum
                0x380f_ffff_c000_0000, // the largest binary32 subnormal
                0x3810_0000_0000_0000, // the smallest normal binary32 value and its neighbours
                0x3820_0000_0000_0000,
                0x36a0_0000_0000_0000, // the smallest binary32 subnormal
                0x47ef_ffff_e000_0000, // the largest binary32 value, and what rounds past it
                0x47ef_ffff_f000_0000,
                0x47e0_0000_0000_0000,
                0x3ff0_0000_1000_0000, // binary32 midpoints, and one bit to either side
                0x3ff0_0000_3000_0000,
                0x3ff0_0000_1000_0001,
                0x3ff0_0000_0fff_ffff,
                0x41e0_0000_0000_0000, // 2^31
                0x41df_ffff_ffc0_0000, // 2^31 - 1
            ];
            let sign = self.next() & (1 << 63);
            let bits = match self.below(10) {
                0 | 1 => self.pick(&SPECIAL),
                2 => f64::from(self.below(64)).to_bits(),
                3 => (f64::from(self.below(4096)) / 16.).to_bits(),
                // Few significant bits: exact sums, products and midpoints.
                4 => (self.next() & 0x000f_0000_f000_0000) | (1023 - 28 + self.next() % 56) << 52,
                5 | 6 => f64::from(f32::from_bits(self.next() as u32 & 0x7fff_ffff)).to_bits(),
                7 | 8 => {
                    let f = (self.next() as u32 & 0x007f_ffff) | (120 + self.below(14)) << 23;
                    f64::from(f32::from_bits(f)).to_bits()
                }
                _ => self.next() & !(1 << 63),
            };
            bits | sign
        }

        fn registers(&mut self) -> [[u64; 2]; 32] {
            let mut fpr = [[0; 2]; 32];
            for pair in fpr.iter_mut().take(8) {
                *pair = [self.operand(), self.operand()];
            }
            // Related operands: cancellation, and sums that end on a midpoint.
            match self.below(5) {
                0 => fpr[2] = fpr[1],
                1 => fpr[2] = fpr[1].map(|bits| bits ^ (1 << 63)),
                2 => {
                    fpr[3] = [1f64.to_bits(); 2];
                    fpr[2] = fpr[1].map(|bits| {
                        (f64::from_bits(bits) * -(1. + f64::EPSILON * 2f64.powi(28))).to_bits()
                    });
                }
                // (1 + 2^-30) (1 - 2^-30) rounds to 1, and its sum with B is exact.
                3 => {
                    fpr[1] = [0x3ff0_0000_0040_0000, 0x3fef_ffff_ff80_0000];
                    fpr[3] = [fpr[1][1], fpr[1][0]];
                    fpr[2] = [(); 2].map(|()| f64::from(self.below(3)).to_bits());
                }
                _ => {}
            }
            fpr
        }
    }

    fn a_form(op: u32, d: u32, a: u32, b: u32, c: u32, xo: u32) -> u32 {
        (op << 26) | (d << 21) | (a << 16) | (b << 11) | (c << 6) | (xo << 1)
    }

    /// Every operation the JIT does inline, on registers `a`, `b` and `c`.
    fn operations(d: u32, a: u32, b: u32, c: u32) -> Vec<(&'static str, u32)> {
        let x = |op, rt, ra, rb, xo| x_form(op, rt, ra, rb, xo, false);
        vec![
            ("fadds", a_form(59, d, a, b, 0, 21)),
            ("fsubs", a_form(59, d, a, b, 0, 20)),
            ("fmuls", a_form(59, d, a, 0, c, 25)),
            ("fdivs", a_form(59, d, a, b, 0, 18)),
            ("fmadds", a_form(59, d, a, b, c, 29)),
            ("fmsubs", a_form(59, d, a, b, c, 28)),
            ("fnmadds", a_form(59, d, a, b, c, 31)),
            ("fnmsubs", a_form(59, d, a, b, c, 30)),
            ("frsp", x(63, d, 0, b, 12)),
            ("ps_add", a_form(4, d, a, b, 0, 21)),
            ("ps_sub", a_form(4, d, a, b, 0, 20)),
            ("ps_mul", a_form(4, d, a, 0, c, 25)),
            ("ps_div", a_form(4, d, a, b, 0, 18)),
            ("ps_madd", a_form(4, d, a, b, c, 29)),
            ("ps_msub", a_form(4, d, a, b, c, 28)),
            ("ps_nmadd", a_form(4, d, a, b, c, 31)),
            ("ps_nmsub", a_form(4, d, a, b, c, 30)),
            ("ps_sum0", a_form(4, d, a, b, c, 10)),
            ("ps_sum1", a_form(4, d, a, b, c, 11)),
            ("ps_muls0", a_form(4, d, a, 0, c, 12)),
            ("ps_muls1", a_form(4, d, a, 0, c, 13)),
            ("ps_madds0", a_form(4, d, a, b, c, 14)),
            ("ps_madds1", a_form(4, d, a, b, c, 15)),
            ("ps_sel", a_form(4, d, a, b, c, 23)),
            ("fsel", a_form(63, d, a, b, c, 23)),
            ("fmr", x(63, d, 0, b, 72)),
            ("fneg", x(63, d, 0, b, 40)),
            ("fabs", x(63, d, 0, b, 264)),
            ("fnabs", x(63, d, 0, b, 136)),
            ("ps_mr", x(4, d, 0, b, 72)),
            ("ps_neg", x(4, d, 0, b, 40)),
            ("ps_abs", x(4, d, 0, b, 264)),
            ("ps_nabs", x(4, d, 0, b, 136)),
            ("ps_merge00", x(4, d, a, b, 528)),
            ("ps_merge01", x(4, d, a, b, 560)),
            ("ps_merge10", x(4, d, a, b, 592)),
            ("ps_merge11", x(4, d, a, b, 624)),
            ("fcmpu", x(63, (d & 7) << 2, a, b, 0)),
            ("fcmpo", x(63, (d & 7) << 2, a, b, 32)),
            ("ps_cmpu0", x(4, (d & 7) << 2, a, b, 0)),
            ("ps_cmpo0", x(4, (d & 7) << 2, a, b, 32)),
            ("ps_cmpu1", x(4, (d & 7) << 2, a, b, 64)),
            ("ps_cmpo1", x(4, (d & 7) << 2, a, b, 96)),
            ("fctiwz", x(63, d, 0, b, 15)),
        ]
    }

    /// `body` in a loop, compiled on its second round.
    fn pair(body: &[u32]) -> [Machine; 2] {
        let mut program = body.to_vec();
        program.push(b_rel(-4 * body.len() as i32, false));
        [true, false].map(|jit| {
            let mut m = make_machine(&program, jit, 2);
            m.cpu.spr[920] = ppc::HID2_PSE;
            m.cpu.gpr[3] = DATA_EA;
            // An exception ends in a loop at its vector.
            for vector in [0x300, 0x700, 0x800] {
                m.write_physical(vector, &b_rel(0, false).to_be_bytes())
                    .unwrap();
            }
            m
        })
    }

    fn run(pair: &mut [Machine; 2], instructions: usize, set: impl Fn(&mut Machine)) -> [u32; 2] {
        let [jit, reference] = pair.each_mut().map(|m| {
            m.cpu.pc = CODE_EA;
            set(m);
            m.run(instructions as u64)
        });
        assert_eq!(jit, reference);
        [pair[0].cpu.fpscr, pair[1].cpu.fpscr]
    }

    #[test]
    fn every_operation_matches_the_evaluator_on_random_and_special_operands() {
        let mut random = Random(0x1234_5678_9abc_def1);
        let next = a_form(4, 7, 4, 5, 0, 21); // ps_add f7, f4, f5
        for dst in [6, 1, 2, 3] {
            for (name, word) in operations(dst, 1, 2, 3) {
                // Alone, with its flags in FPSCR, and before arithmetic that replaces them.
                for body in [&[word][..], &[word, next][..]] {
                    let mut machines = pair(body);
                    let mut calls = 0;
                    for round in 0..1500 {
                        let fpr = random.registers();
                        let status = USUAL | random.pick(&[0, NI, 0x0007_f000, 0x2100_0000]);
                        let before = machines[0].jit_stats();
                        run(&mut machines, body.len() + 1, |m| {
                            m.cpu.fpr = fpr;
                            m.cpu.fpscr = status;
                        });
                        let [jit, reference] = &machines;
                        assert_same_state(
                            jit,
                            reference,
                            &format!(
                                "{name} to f{dst}, {} long, round {round}: {:x?}",
                                body.len(),
                                &fpr[1..6]
                            ),
                        );
                        let after = jit.jit_stats();
                        calls += after.op_float_ok - before.op_float_ok;
                        assert!(
                            round < 4 || after.instructions_executed > before.instructions_executed
                        );
                    }
                    assert!(calls < 1500 * body.len() as u64, "{name}: always called");
                }
            }
        }
    }

    #[test]
    fn ordinary_operands_need_no_call() {
        let mut random = Random(0x0f1e_2d3c_4b5a_6978);
        for (name, word) in operations(6, 1, 2, 3) {
            let mut machines = pair(&[word]);
            for round in 0..200 {
                let mut fpr = [[0; 2]; 32];
                for pair in &mut fpr[1..4] {
                    *pair = [(); 2].map(|()| {
                        let small = f64::from(random.below(9)) - 4.;
                        let rough = f64::from(random.below(1 << 20) as f32 * 1e-3 + 0.1);
                        random.pick(&[small, rough, -rough]).to_bits()
                    });
                }
                if name.contains("div") {
                    fpr[2] = [1.5f64.to_bits(); 2];
                }
                run(&mut machines, 2, |m| {
                    m.cpu.fpr = fpr;
                    m.cpu.fpscr = USUAL;
                });
                let [jit, reference] = &machines;
                assert_same_state(jit, reference, &format!("{name}, round {round}"));
            }
            assert_eq!(machines[0].jit_stats().op_float_ok, 0, "{name}");
        }
    }

    #[test]
    fn other_fpscr_states_and_disabled_units_match_the_evaluator() {
        let mut random = Random(0xfeed_f00d_1357_2468);
        for (name, word) in operations(6, 1, 2, 3) {
            // The status is read back, so a flag left out shows in f8 as well.
            let body = [
                word,
                a_form(59, 7, 6, 2, 0, 21),      // fadds f7, f6, f2
                x_form(63, 8, 0, 0, 583, false), // mffs f8
                d_form(14, 4, 4, 1),             // addi r4, r4, 1
            ];
            let mut machines = pair(&body);
            for round in 0..1000 {
                let fpr = random.registers();
                // Rounding modes, enables, NI and cleared sticky bits, in any mix.
                let status = random.pick(&[0, 0x8000_0000, USUAL])
                    | random.pick(&[0, 0, 1, 2, 3])
                    | random.pick(&[0, 0, 8, 0x10, 0x20, 0x40, 0x80, 0xf8])
                    | random.pick(&[0, NI]);
                let msr = ppc::MSR_IR
                    | ppc::MSR_DR
                    | random.pick(&[ppc::MSR_FP, ppc::MSR_FP, ppc::MSR_FP, 0])
                    | random.pick(&[0, 0x0900]);
                let hid2 = random.pick(&[ppc::HID2_PSE, ppc::HID2_PSE, 0]);
                run(&mut machines, 12, |m| {
                    m.cpu.fpr = fpr;
                    m.cpu.fpscr = status;
                    m.cpu.msr = msr;
                    m.cpu.spr[920] = hid2;
                });
                let [jit, reference] = &machines;
                assert_same_state(
                    jit,
                    reference,
                    &format!("{name}, round {round}, FPSCR {status:x}, MSR {msr:x}, HID2 {hid2:x}"),
                );
            }
        }
    }

    #[test]
    fn mixed_blocks_match_the_evaluator() {
        let mut random = Random(0x5555_aaaa_0123_4567);
        let mut inline = 0;
        for trial in 0..400 {
            let mut body = Vec::new();
            for _ in 0..4 + random.below(20) {
                let [d, a, b, c] = [(); 4].map(|()| random.below(8));
                let all = operations(d, a, b, c);
                body.push(match random.below(16) {
                    // Loads and stores between them, in range and not.
                    0 => d_form(48, d, 3, 8 * random.below(8) as i16), // lfs
                    1 => d_form(52, d, 3, 8 * random.below(8) as i16), // stfs
                    2 => d_form(54, d, 3, 8 * random.below(8) as i16), // stfd
                    3 => d_form(14, 5, 5, 3),                          // addi r5, r5, 3
                    4 => random.pick(&[
                        x_form(63, d, 0, 0, 583, false),           // mffs
                        x_form(63, 0, 0, 0, 38, false) | 29 << 21, // mtfsb1 29 (NI)
                        x_form(63, 0, 0, 0, 70, false) | 6 << 21,  // mtfsb0 6 (XX)
                        x_form(63, 0, 0, 0, 70, false) | 31 << 21, // mtfsb0 31 (RN)
                        x_form(63, 0, 0, 0, 38, false) | 31 << 21, // mtfsb1 31 (RN)
                    ]),
                    5 => a_form(63, d, a, b, 0, 21),     // fadd
                    6 => a_form(63, d, a, 0, c, 25),     // fmul
                    7 => a_form(59, d, a, b, 0, 21) | 1, // fadds.
                    _ => random.pick(&all).1,
                });
            }
            let mut machines = pair(&body);
            for round in 0..24 {
                let fpr = random.registers();
                let status = random.pick(&[USUAL, USUAL, USUAL, 0]);
                let base = random.pick(&[DATA_EA, DATA_EA, DATA_EA, 0x2000_0000]);
                let count = body.len() + 1 + random.below(30) as usize;
                run(&mut machines, count, |m| {
                    m.cpu.fpr = fpr;
                    m.cpu.fpscr = status;
                    m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_FP;
                    m.cpu.gpr[3] = base;
                });
                let [jit, reference] = &machines;
                assert_same_state(
                    jit,
                    reference,
                    &format!("trial {trial}, round {round}: {body:08x?}"),
                );
            }
            inline += machines[0].jit_stats().instructions_executed;
        }
        assert!(inline > 100_000, "{inline}");
    }

    const TABLE: u32 = 0x0001_0000;
    /// A page that only the page table maps, and the frame behind it.
    const PAGED_EA: u32 = 0x7000_0000;
    const PAGED_PHYS: u32 = 0x2_0000;

    /// Loads and stores of every format through `r3`, with and without update, at small offsets.
    fn transfer(random: &mut Random, fr: u32) -> u32 {
        let aligned = 4 * random.below(16) as i16;
        let anywhere = random.below(64) as i16;
        let gqr = random.below(8);
        let single = random.below(2);
        let quantized = |op: u32, d: i16| {
            (op << 26) | fr << 21 | 3 << 16 | single << 15 | gqr << 12 | (d as u32 & 0xfff)
        };
        match random.below(12) {
            0 => d_form(48, fr, 3, aligned),           // lfs
            1 => d_form(50, fr, 3, aligned),           // lfd
            2 => d_form(52, fr, 3, aligned),           // stfs
            3 => d_form(54, fr, 3, aligned),           // stfd
            4 => x_form(31, fr, 3, 4, 983, false),     // stfiwx
            5 => d_form(49, fr, 3, 4),                 // lfsu
            6 => d_form(53, fr, 3, 4),                 // stfsu
            7 | 8 => quantized(56, anywhere),          // psq_l
            9 | 10 => quantized(60, anywhere),         // psq_st
            _ => quantized(random.pick(&[57, 61]), 4), // psq_lu, psq_stu
        }
    }

    #[test]
    fn loads_and_stores_match_the_evaluator() {
        let mut random = Random(0x0bad_cafe_dead_10cc);
        let (mut calls, mut accesses) = (0, 0);
        for trial in 0..500 {
            let mut body = Vec::new();
            let mut transfers = 0;
            for _ in 0..3 + random.below(12) {
                let [d, a, b, c] = [(); 4].map(|()| random.below(8));
                if random.below(4) == 0 {
                    let all = operations(d, a, b, c);
                    body.push(random.pick(&all).1);
                } else {
                    body.push(transfer(&mut random, d));
                    transfers += 1;
                }
            }
            // Quantization that stays for the trial but in one round of eight.
            let control = |random: &mut Random| {
                let kinds = [0, 0, 4, 5, 6, 7, 4, 5, 6, 7, 1];
                let half = |random: &mut Random| {
                    let scales = [0, random.below(64)];
                    random.pick(&kinds) | random.pick(&scales) << 8
                };
                half(random) << 16 | half(random)
            };
            let gqrs = [(); 8].map(|()| control(&mut random));
            let mut machines = pair(&body);
            for m in &mut machines {
                if trial % 2 == 0 {
                    // Every store calls the hook.
                    m.watched1 = std::rc::Rc::new(std::array::from_fn(|_| (!0u64).into()));
                }
                m.write_spr(25, TABLE).unwrap();
                m.cpu.sr[7] = 0x2000_0123;
                // Two pages next to each other whose frames are not.
                for (page, frame) in [(0u32, PAGED_PHYS), (1, PAGED_PHYS + 0x2000)] {
                    let pte = TABLE | (((0x123 ^ page) & 0x3ff) << 6);
                    let upper = 0x8000_0000u32 | (0x123 << 7);
                    m.write_physical(pte, &upper.to_be_bytes()).unwrap();
                    m.write_physical(pte + 4, &(frame | 2).to_be_bytes())
                        .unwrap();
                }
            }
            for round in 0..40 {
                let fpr = random.registers();
                let mut bytes = Vec::new();
                for _ in 0..64 {
                    let value = f64::from_bits(random.operand());
                    let words = [
                        (value as f32).to_bits(),
                        0x7f80_0001 | random.next() as u32 & 0x803f_ffff, // signaling NaN
                        random.next() as u32,
                        random.next() as u32 & 0x807f_ffff, // subnormal
                    ];
                    let word = random.pick(&words);
                    bytes.extend(word.to_be_bytes());
                }
                let usual = round < 4 || random.below(4) != 0;
                let base = if usual {
                    random.pick(&[DATA_EA, 0xc000_8000, PAGED_EA + 0x40])
                } else {
                    // Unaligned, over the end of a page, of RAM, and nowhere.
                    random.pick(&[
                        DATA_EA + 1,
                        DATA_EA + 2,
                        PAGED_EA + 0xfe0,
                        PAGED_EA + 0xfe2,
                        0x817f_ffe0,
                        0x2000_0000,
                    ])
                };
                let gqr = if usual {
                    gqrs
                } else {
                    [(); 8].map(|()| control(&mut random))
                };
                let off = random.below(24) == 0 && round > 4;
                let pairs = random.below(24) != 0 || round <= 4;
                let count = body.len() * (1 + random.below(2) as usize) + 1;
                let before = machines[0].jit_stats();
                run(&mut machines, count, |m| {
                    m.cpu.fpr = fpr;
                    m.cpu.fpscr = USUAL;
                    m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | if off { 0 } else { ppc::MSR_FP };
                    m.cpu.spr[920] = if pairs { ppc::HID2_PSE } else { 0 };
                    m.cpu.spr[912..920].copy_from_slice(&gqr);
                    m.cpu.gpr[3] = base;
                    m.cpu.gpr[4] = 8;
                    for at in [
                        DATA_PHYS,
                        PAGED_PHYS,
                        PAGED_PHYS + 0xf80,
                        PAGED_PHYS + 0x2000,
                    ] {
                        m.write_physical(at, &bytes).unwrap();
                    }
                });
                let [jit, reference] = &machines;
                let context = format!("trial {trial}, round {round}, r3 {base:08x}: {body:08x?}");
                assert_same_state(jit, reference, &context);
                let low = |m: &Machine| m.mem1[..PAGED_PHYS as usize + 0x4000].to_vec();
                assert!(low(jit) == low(reference), "{context}: RAM");
                if usual && pairs && round >= 4 && !off {
                    let after = jit.jit_stats();
                    calls += after.op_psq_ok + after.mem_float_ok
                        - before.op_psq_ok
                        - before.mem_float_ok;
                    accesses += transfers;
                }
            }
            assert!(machines[0].mem1 == machines[1].mem1, "trial {trial}: RAM");
        }
        // NaNs, denormals and unaligned accesses go to the helper; most must not.
        assert!(calls * 3 < accesses, "{calls} calls of {accesses}");
    }
}

/// JIT code that calls built functions, which return there without the dispatcher.
mod built_calls {
    use super::*;
    use std::cell::Cell;

    const BLR: u32 = 0x4e80_0020;
    const ISYNC: u32 = 0x4c00_012c;
    /// Where the section lies after the start of the program, in words.
    const SECTION: usize = 32;
    const WORDS: usize = 56;
    const PLAIN: usize = 0;
    const ELSEWHERE: usize = 4;
    const NESTED: usize = 8;
    const REWRITES: usize = 12;
    const NEVER: usize = 24;
    const TICKS: usize = 28;
    const MAPS: usize = 32;
    const TRACKS: usize = 40;
    const THROUGH: usize = 42;
    const REMAPS: usize = 44;
    /// The addresses that MAPS moves between the first 128 KiB of memory and the next.
    const WINDOW: u32 = 0x2000_0000;
    const MOVED: u32 = 0x0002_0000;
    /// Called by built code, itself not built: after the caller's loop.
    const LEAF: usize = 16;

    const fn icbi(rb: u32) -> u32 {
        x_form(31, 0, 0, rb, 982, false)
    }

    const FUNCTIONS: [u32; WORDS] = [
        // PLAIN: its first word is one that REWRITES changes.
        d_form(14, 8, 8, 3), // addi r8, r8, 3
        d_form(32, 9, 3, 0), // lwz r9, 0(r3)
        d_form(36, 8, 3, 0), // stw r8, 0(r3)
        BLR,
        // ELSEWHERE: returns two instructions after the one that follows its call.
        mfspr(12, 8),
        d_form(14, 12, 12, 8), // addi r12, r12, 8
        mtspr(8, 12),
        BLR,
        // NESTED: calls the leaf, which is JIT code.
        mfspr(13, 8),
        b_rel(4 * (LEAF as i32 - (SECTION + NESTED + 1) as i32), true),
        mtspr(8, 13),
        BLR,
        // REWRITES: PLAIN's first word (so its own section goes), a word of the caller after
        // the call, and an instruction BAT, which retires what depends on the mapping. In one
        // round of 16, so that code is compiled again in between.
        28 << 26 | 4 << 21 | 18 << 16 | 15, // andi. r18, r4, 15
        bc_rel(4, 2, 40, false),            // bne to the blr
        x_form(31, 22, 22, 23, 316, false), // xor r22, r22, r23
        d_form(36, 22, 20, 0),              // stw r22, 0(r20)
        icbi(20),
        x_form(31, 24, 24, 23, 316, false), // xor r24, r24, r23
        d_form(36, 24, 21, 0),              // stw r24, 0(r21)
        icbi(21),
        x_form(31, 25, 25, 26, 316, false), // xor r25, r25, r26
        mtspr(535, 25),
        ISYNC,
        BLR,
        // NEVER: a loop that does not return.
        d_form(14, 10, 10, 1), // addi r10, r10, 1
        d_form(36, 10, 3, 8),  // stw r10, 8(r3)
        b_rel(-8, false),
        0x6000_0000,
        // TICKS: reads the time base and has the decrementer pass zero soon, in the last word of
        // the section, so that JIT code goes on right after.
        31 << 26 | 15 << 21 | 0x0c << 16 | 8 << 11 | 371 << 1, // mftb r15
        x_form(31, 16, 16, 15, 266, false),                    // add r16, r16, r15
        b_rel(4 * (WORDS - 1 - (TICKS + 2)) as i32, false),
        0x6000_0000,
        // MAPS: moves the window in one round of 16, for code and data, and goes on at PLAIN's
        // place in it: that is PLAIN, or code of its own that is not built.
        28 << 26 | 4 << 21 | 18 << 16 | 15, // andi. r18, r4, 15
        bc_rel(4, 2, 16, false),            // bne to the mtctr
        x_form(31, 28, 28, 29, 316, false), // xor r28, r28, r29
        mtspr(541, 28),
        mtspr(533, 28),
        mtspr(9, 30),
        0x4e80_0420, // bctr
        0x6000_0000,
        // TRACKS: `run` starts or ends the tracking of stores here, as a DSP job does.
        0x6000_0000,
        BLR,
        // THROUGH: MAPS by its place in the window, which moves under it.
        mtspr(9, 0),
        0x4e80_0420, // bctr
        // REMAPS: changes a word of the page table entry of its caller, in one round of 16.
        28 << 26 | 4 << 21 | 18 << 16 | 15, // andi. r18, r4, 15
        bc_rel(4, 2, 20, false),            // bne to the blr
        x_form(31, 22, 22, 23, 316, false), // xor r22, r22, r23
        d_form(36, 22, 20, 0),              // stw r22, 0(r20)
        x_form(31, 0, 0, 21, 306, false),   // tlbie r21
        x_form(31, 0, 0, 0, 566, false),    // tlbsync
        BLR,
        0x6000_0000,
        0x6000_0000,
        0x6000_0000,
        0x6000_0000,
        mtspr(22, 31), // the end of TICKS: mtdec r31
    ];
    const fn bytes(words: [u32; WORDS]) -> [[u8; 4]; WORDS] {
        let mut out = [[0; 4]; WORDS];
        let mut at = 0;
        while at < WORDS {
            out[at] = words[at].to_be_bytes();
            at += 1;
        }
        out
    }
    const fn entries() -> [[u8; 4]; WORDS] {
        let mut out = [[0; 4]; WORDS];
        let mut at = 0;
        while at < WORDS {
            out[at] = (32 * (at as u32 + 1)).to_be_bytes();
            at += 1;
        }
        out
    }
    const ORIGINAL: [[u8; 4]; WORDS] = bytes(FUNCTIONS);
    const ENTRIES: [[u8; 4]; WORDS] = entries();
    static TABLE: crate::RuntimeTable = crate::RuntimeTable {
        version: crate::INTERFACE_VERSION,
        regions: &[crate::Region {
            module: 0,
            section: 0,
            address: Some(CODE_EA + 4 * SECTION as u32),
            original: ORIGINAL.as_flattened(),
            entries: ENTRIES.as_flattened(),
            relocations: &[],
            unresolved_offset: None,
            run,
        }],
    };

    thread_local! {
        /// The lowest and the highest host stack address `run` had, and its calls.
        static STACK: Cell<(usize, usize, u64)> = const { Cell::new((usize::MAX, 0, 0)) };
    }

    /// Runs the section from the program counter on, as built code does: until it is left, or
    /// the shared checks after an instruction say so.
    fn run(m: &mut Machine, _: u32, deadline: u64) {
        let here = std::ptr::from_ref(&deadline).addr();
        STACK.with(|s| {
            let (low, high, calls) = s.get();
            s.set((low.min(here), high.max(here), calls + 1));
        });
        // The section can also be entered through the window.
        let first = (CODE_EA + 4 * SECTION as u32) & (MOVED - 1);
        let start = m.cpu.pc & !(MOVED - 1) | first;
        while m.cpu.pc.wrapping_sub(start) < 4 * WORDS as u32 {
            let at = (m.cpu.pc - start) as usize / 4;
            let word = FUNCTIONS[at];
            let op = ppc::lower(word);
            let ran = m.compiled_instruction(deadline, word, |m| {
                if at == TRACKS {
                    if m.dsp_dirty.is_none() {
                        m.enable_test_dsp_dirty();
                    } else {
                        for (at, word) in m.test_dsp_dirty_mem1_words().to_vec().iter().enumerate()
                        {
                            let sum = (*word ^ *word >> 32) as u32;
                            m.cpu.gpr[27] = m.cpu.gpr[27].rotate_left(1) ^ sum ^ at as u32;
                        }
                        m.dsp_dirty = None;
                        m.refresh_region_pointers();
                    }
                }
                m.evaluate_exact(&op)
            });
            if !ran {
                break;
            }
        }
    }

    const fn call(from: usize, function: usize) -> u32 {
        b_rel(4 * ((SECTION + function) as i32 - from as i32), true)
    }

    /// The loop, with a decrementer handler when `interrupts`.
    fn machine(jit: bool, interrupts: bool, last: usize) -> Machine {
        let mut program = [0x6000_0000u32; SECTION + WORDS + 1];
        let code = [
            d_form(14, 4, 4, 1), // loop: addi r4, r4, 1
            call(1, PLAIN),
            d_form(14, 5, 5, 3), // addi r5, r5, 3: REWRITES changes it to 5 and back
            call(3, ELSEWHERE),
            d_form(14, 6, 6, 1), // skipped
            d_form(14, 6, 6, 1), // skipped
            d_form(14, 7, 7, 1), // addi r7, r7, 1
            call(7, NESTED),
            call(8, last),
            d_form(32, 1, 2, 0),      // lwz r1, 0(r2): through the window
            d_form(36, 1, 3, 0x1000), // stw r1, 0x1000(r3)
            x_form(31, 27, 27, 1, 266, false), // add r27, r27, r1
            x_form(31, 11, 11, 9, 266, false), // add r11, r11, r9
            b_rel(-52, false),        // b loop
        ];
        program[..code.len()].copy_from_slice(&code);
        program[LEAF] = d_form(14, 14, 14, 1); // addi r14, r14, 1
        program[LEAF + 1] = BLR;
        program[SECTION..SECTION + WORDS].copy_from_slice(&FUNCTIONS);
        program[SECTION + WORDS] = BLR;
        let mut m = bound_test_machine(&program, &TABLE, jit);
        m.cpu.gpr[3] = DATA_EA;
        m.cpu.gpr[20] = CODE_EA + 4 * (SECTION + PLAIN) as u32;
        m.cpu.gpr[21] = CODE_EA + 8;
        m.cpu.gpr[22] = FUNCTIONS[PLAIN];
        m.cpu.gpr[23] = 3 ^ 5;
        m.cpu.gpr[24] = code[2];
        m.cpu.gpr[26] = 0x0010_0000;
        // The window, and what lies in its other place.
        m.cpu.gpr[2] = WINDOW | DATA_EA & (MOVED - 1);
        m.cpu.gpr[28] = 2;
        m.cpu.gpr[29] = MOVED;
        m.cpu.gpr[30] = WINDOW | ((CODE_EA & (MOVED - 1)) + 4 * (SECTION + PLAIN) as u32);
        m.cpu.gpr[31] = 0;
        for upper in [532, 540] {
            m.cpu.spr[upper] = WINDOW | 3;
            m.cpu.spr[upper + 1] = 2;
        }
        m.ibat_valid = false;
        m.dbat_valid = false;
        m.cpu.gpr[0] = m.cpu.gpr[30] + 4 * (MAPS - PLAIN) as u32;
        let place = |address: u32| MOVED | address & (MOVED - 1);
        let mut other = FUNCTIONS;
        other[PLAIN] = d_form(14, 27, 27, 77); // addi r27, r27, 77
        other[PLAIN + 1] = BLR;
        other[MAPS + 5] = d_form(14, 27, 27, 55); // addi r27, r27, 55
        other[MAPS + 6] = BLR;
        for (at, word) in other.iter().enumerate() {
            let to = place(m.cpu.gpr[30]) + 4 * at as u32;
            m.write_physical(to, &word.to_be_bytes()).unwrap();
        }
        m.write_physical(place(DATA_EA), &0x1234_5678u32.to_be_bytes())
            .unwrap();
        if interrupts {
            let handler = [
                d_form(14, 17, 17, 1), // addi r17, r17, 1
                d_form(14, 19, 0, 7),  // li r19, 7
                mtspr(22, 19),         // mtdec r19
                0x4c00_0064,           // rfi
            ];
            for (at, word) in handler.iter().enumerate() {
                m.write_physical(0x900 + 4 * at as u32, &word.to_be_bytes())
                    .unwrap();
            }
            m.cpu.msr |= ppc::MSR_EE;
            m.cpu.spr[22] = 5;
        }
        m
    }

    /// The caller in a page that the page table maps, which REMAPS moves to another frame with
    /// other code there, or takes away, so that the return faults and a handler puts it back.
    fn paged_machine(jit: bool, interrupts: bool, lost: bool) -> Machine {
        const EA: u32 = 0x7000_0000;
        const TABLE: u32 = 0x0008_0000;
        const VSID: u32 = 0x123;
        let mut m = machine(jit, interrupts, PLAIN);
        m.write_spr(25, TABLE).unwrap();
        m.cpu.sr[7] = 0x2000_0000 | VSID;
        let pte = TABLE | ((VSID ^ (EA >> 12 & 0xffff)) & 0x3ff) << 6;
        let upper = 0x8000_0000 | VSID << 7 | EA >> 22 & 0x3f;
        let frames = [0x20_0000u32, 0x22_0000];
        let lower = frames[0] | 2;
        let mut put = |at: u32, word: u32| m.write_physical(at, &word.to_be_bytes()).unwrap();
        put(pte, upper);
        put(pte + 4, lower);
        for (frame, step) in frames.into_iter().zip([1, 100]) {
            let code = [
                d_form(14, 4, 4, 1), // loop: addi r4, r4, 1
                mtspr(9, 25),
                0x4e80_0421,            // bctrl: REMAPS
                d_form(14, 5, 5, step), // addi r5, r5, step
                mtspr(9, 26),
                0x4e80_0421,            // bctrl: PLAIN
                d_form(14, 7, 7, step), // addi r7, r7, step
                b_rel(-28, false),      // b loop
            ];
            for (at, word) in code.into_iter().enumerate() {
                put(frame + 4 * at as u32, word);
            }
        }
        // An instruction storage interrupt: map the page again.
        let handler = [
            d_form(14, 16, 16, 1),              // addi r16, r16, 1
            x_form(31, 22, 22, 23, 316, false), // xor r22, r22, r23
            d_form(36, 22, 20, 0),              // stw r22, 0(r20)
            0x4c00_0064,                        // rfi
        ];
        for (at, word) in handler.into_iter().enumerate() {
            put(0x400 + 4 * at as u32, word);
        }
        let function = |at: usize| CODE_EA + 4 * (SECTION + at) as u32;
        m.cpu.gpr[25] = function(REMAPS);
        m.cpu.gpr[26] = function(PLAIN);
        m.cpu.gpr[21] = EA;
        // The handlers run without translation and use the same address of the entry.
        m.cpu.msr &= !ppc::MSR_DR;
        m.cpu.gpr[3] = DATA_EA - 0x8000_0000;
        m.cpu.gpr[20] = if lost { pte } else { pte + 4 };
        m.cpu.gpr[22] = if lost { upper } else { lower };
        m.cpu.gpr[23] = if lost {
            0x8000_0000
        } else {
            frames[0] ^ frames[1]
        };
        m.cpu.pc = EA;
        m
    }

    #[test]
    fn return_to_a_page_that_changed_meanwhile() {
        for (interrupts, lost) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut pair = [true, false].map(|jit| paged_machine(jit, interrupts, lost));
            for budget in (1..90).chain([400, 5_000, 40_000]) {
                let label = format!("interrupts {interrupts}, lost {lost}, budget {budget}");
                step(&mut pair, budget, &label);
            }
            let m = &pair[0];
            assert_eq!(m.cpu.gpr[16] > 50, lost, "{} faults", m.cpu.gpr[16]);
            assert_eq!(m.cpu.gpr[5] > 20 * m.cpu.gpr[4], !lost, "{}", m.cpu.gpr[5]);
            assert_eq!(m.cpu.gpr[17] > 100, interrupts, "{}", m.cpu.gpr[17]);
            let stats = m.jit_stats();
            assert!(stats.built_calls > 1_000, "{}", stats.built_calls);
            assert!(
                stats.built_returns * 2 > stats.built_calls,
                "{} of {}",
                stats.built_returns,
                stats.built_calls
            );
        }
    }

    fn step(pair: &mut [Machine; 2], budget: u64, label: &str) {
        for m in pair.iter_mut() {
            assert_eq!(m.run(budget), Stop::Budget, "{label}");
        }
        assert_same_state(&pair[0], &pair[1], label);
    }

    #[test]
    fn match_the_dispatcher_at_every_deadline_and_interrupt() {
        for (interrupts, last) in [
            (false, PLAIN),
            (true, PLAIN),
            (false, REWRITES),
            (true, REWRITES),
            (false, TICKS),
            (true, TICKS),
            (false, MAPS),
            (true, MAPS),
            (false, THROUGH),
            (true, THROUGH),
            (false, TRACKS),
            (true, TRACKS),
        ] {
            let mut pair = [true, false].map(|jit| machine(jit, interrupts, last));
            STACK.set((usize::MAX, 0, 0));
            for budget in (1..90).chain([400, 5_000, 40_000]) {
                let label = format!("interrupts {interrupts}, last {last}, budget {budget}");
                step(&mut pair, budget, &label);
            }
            let m = &pair[0];
            assert_eq!(m.cpu.gpr[6], 0, "a call returned to the wrong place");
            assert!(m.cpu.gpr[14] > 500, "{} leaf calls", m.cpu.gpr[14]);
            let taken = m.cpu.gpr[17];
            assert_eq!(taken > 100, interrupts, "{taken} interrupts, last {last}");
            let calls = m.jit_stats().built_calls;
            assert!(calls > 1_000, "{calls} calls from JIT code, last {last}");
        }
    }

    /// Loads and stores of the called function fault, and the handler goes on after each.
    #[test]
    fn a_called_function_that_faults() {
        for interrupts in [false, true] {
            let mut pair = [true, false].map(|jit| {
                let mut m = machine(jit, interrupts, PLAIN);
                let handler = [
                    mfspr(16, 26),
                    d_form(14, 16, 16, 4), // addi r16, r16, 4
                    mtspr(26, 16),
                    d_form(14, 15, 15, 1), // addi r15, r15, 1
                    0x4c00_0064,           // rfi
                ];
                for (at, word) in handler.into_iter().enumerate() {
                    m.write_physical(0x300 + 4 * at as u32, &word.to_be_bytes())
                        .unwrap();
                }
                m.cpu.gpr[3] = 0x3000_0000; // mapped by nothing
                m
            });
            for budget in (1..90).chain([400, 5_000, 40_000]) {
                let label = format!("interrupts {interrupts}, budget {budget}");
                step(&mut pair, budget, &label);
            }
            let m = &pair[0];
            // Two in each of the two calls of PLAIN, and the store of the loop itself.
            assert!(m.cpu.gpr[15] > 4 * m.cpu.gpr[4], "{}", m.cpu.gpr[15]);
            assert_eq!(m.cpu.gpr[17] > 100, interrupts, "{}", m.cpu.gpr[17]);
            let calls = m.jit_stats().built_calls;
            assert!(calls > 1_000, "{calls} calls from JIT code");
        }
    }

    #[test]
    fn find_the_way_back_in_the_dispatch_table() {
        let mut m = machine(true, false, PLAIN);
        m.run(2_000);
        let warm = m.jit_stats();
        m.run(20_000);
        let stats = m.jit_stats().delta(warm);
        // All but the return of NESTED's leaf, which is built code itself, go on in JIT code.
        assert!(stats.built_calls > 2_000);
        assert!(
            stats.built_returns * 10 > stats.built_calls * 9,
            "{} of {}",
            stats.built_returns,
            stats.built_calls
        );
    }

    #[test]
    fn keep_the_host_stack_flat() {
        let mut m = machine(true, false, PLAIN);
        m.run(2_000);
        STACK.set((usize::MAX, 0, 0));
        // One run, so every call comes from the same `run_slice`.
        assert_eq!(m.run(200_000), Stop::Budget);
        let (low, high, calls) = STACK.get();
        assert!(
            calls > 20_000 && high - low < 4096,
            "{calls}, {low:#x}..{high:#x}"
        );
        assert!(m.jit_stats().built_calls > 20_000);
    }

    #[test]
    fn leave_a_function_that_never_returns_at_the_deadline() {
        for interrupts in [false, true] {
            let mut pair = [true, false].map(|jit| machine(jit, interrupts, NEVER));
            // Compiled first, with a function that returns in its place.
            let site = CODE_EA - 0x8000_0000 + 32;
            for m in &mut pair {
                m.write_physical(site, &call(8, PLAIN).to_be_bytes())
                    .unwrap();
            }
            step(&mut pair, 1_000, "before");
            for m in &mut pair {
                m.write_physical(site, &call(8, NEVER).to_be_bytes())
                    .unwrap();
                m.invalidate(CODE_EA + 32).unwrap();
            }
            for budget in [1_000, 1, 2, 3, 50, 7_000] {
                step(&mut pair, budget, &format!("budget {budget}"));
            }
            assert!(pair[0].cpu.gpr[10] > 1_000);
        }
    }

    #[test]
    fn go_on_from_a_saved_state() {
        for last in [PLAIN, REWRITES, TICKS, MAPS, THROUGH] {
            let mut pair = [true, false].map(|jit| {
                let mut m = machine(jit, true, last);
                let hardware = crate::HardwareConfig::default();
                m.attach_gamecube(hardware, vec![], None, crate::hw::SilentHost);
                m
            });
            step(&mut pair, 3_000, "warm");
            for round in 0..40 {
                // Every place in the loop, its functions and the handler.
                step(&mut pair, 1 + round, "on the way");
                let states = pair.each_mut().map(|m| m.save_state().unwrap());
                step(&mut pair, 700, "after the save");
                let end = pair[0].cpu.clone();
                for (m, state) in pair.iter_mut().zip(&states) {
                    m.restore_state(state).unwrap();
                }
                step(&mut pair, 700, "after the load");
                assert_eq!(pair[0].cpu, end, "round {round}");
            }
            let calls = pair[0].jit_stats().built_calls;
            assert!(calls > 1_000, "{calls} calls from JIT code, last {last}");
        }
    }
}

/// A module copied over another at the same address by code that invalidates only its first
/// line, as linkers do that patch a few words (spec 01 section 7).
mod module_reload {
    use super::*;

    const MODULE: u32 = 0x10_0000;
    const SOURCES: [u32; 2] = [0x11_0000, 0x12_0000];
    /// Three functions: in the line of the `icbi`, in another line, and in another page.
    const FUNCTIONS: [usize; 3] = [0, 16, 1024];
    const WORDS: usize = 1032;
    const STEPS: [i16; 2] = [1, 100];

    const fn module(step: i16) -> [[u8; 4]; WORDS] {
        let mut words = [0x6000_0000u32.to_be_bytes(); WORDS];
        let mut i = 0;
        while i < 3 {
            let reg = 11 + i as u32;
            words[FUNCTIONS[i]] = d_form(14, reg, reg, step).to_be_bytes();
            words[FUNCTIONS[i] + 1] = 0x4e80_0020u32.to_be_bytes();
            i += 1;
        }
        words
    }
    const fn entries() -> [[u8; 4]; WORDS] {
        let mut entries = [[0; 4]; WORDS];
        let mut i = 0;
        while i < 3 {
            entries[FUNCTIONS[i]] = (32 * (i as u32 + 1)).to_be_bytes();
            i += 1;
        }
        entries
    }
    static MODULES: [[[u8; 4]; WORDS]; 2] = [module(STEPS[0]), module(STEPS[1])];
    static ENTRIES: [[u8; 4]; WORDS] = entries();
    static UNBOUND: crate::RuntimeTable = crate::RuntimeTable {
        version: crate::INTERFACE_VERSION,
        regions: &[],
    };
    static BOUND: crate::RuntimeTable = crate::RuntimeTable {
        version: crate::INTERFACE_VERSION,
        regions: &[crate::Region {
            module: 7,
            section: 0,
            address: None,
            original: MODULES[0].as_flattened(),
            entries: ENTRIES.as_flattened(),
            relocations: &[],
            unresolved_offset: None,
            run,
        }],
    };

    /// Runs the first module's own words, whatever memory holds, as built code does.
    fn run(m: &mut Machine, _: u32, deadline: u64) {
        let start = 0x8000_0000 + MODULE;
        while m.cpu.pc.wrapping_sub(start) < 4 * WORDS as u32 {
            let word = u32::from_be_bytes(MODULES[0][(m.cpu.pc - start) as usize / 4]);
            let op = ppc::lower(word);
            if !m.compiled_instruction(deadline, word, |m| m.evaluate_exact(&op)) {
                break;
            }
        }
    }

    fn machine(table: &'static crate::RuntimeTable, jit: bool) -> Machine {
        let call = |from: usize, function: usize| {
            let to = 0x8000_0000 + MODULE + 4 * FUNCTIONS[function] as u32;
            b_rel(to.wrapping_sub(CODE_EA + 4 * from as u32) as i32, true)
        };
        let program = [
            call(0, 0), // loop
            call(1, 1),
            call(2, 2),
            d_form(14, 4, 4, 1),                // addi r4, r4, 1
            d_form(28, 4, 6, 15),               // andi. r6, r4, 15
            bc_rel(4, 2, -20, false),           // bne loop
            x_form(31, 20, 20, 21, 316, false), // the other module: swap r20 and r21
            x_form(31, 21, 21, 20, 316, false),
            x_form(31, 20, 20, 21, 316, false),
            d_form(14, 9, 20, -4),
            d_form(14, 10, 22, -4),
            d_form(14, 6, 0, WORDS as i16), // li r6, WORDS
            mtspr(9, 6),
            d_form(33, 7, 9, 4),              // lwzu r7, 4(r9)
            d_form(37, 7, 10, 4),             // stwu r7, 4(r10)
            bc_rel(16, 0, -8, false),         // bdnz
            x_form(31, 0, 0, 22, 982, false), // icbi 0, r22
            0x4c00_012c,                      // isync
            b_rel(-72, false),                // b loop
        ];
        let mut m = bound_test_machine(&program, table, jit);
        for (at, module) in SOURCES.into_iter().zip(&MODULES) {
            m.write_physical(at, module.as_flattened()).unwrap();
        }
        m.write_physical(MODULE, MODULES[0].as_flattened()).unwrap();
        m.cpu.gpr[20] = 0x8000_0000 + SOURCES[0];
        m.cpu.gpr[21] = 0x8000_0000 + SOURCES[1];
        m.cpu.gpr[22] = 0x8000_0000 + MODULE;
        m
    }

    fn machines() -> [Machine; 3] {
        [
            machine(&UNBOUND, false),
            machine(&UNBOUND, true),
            machine(&BOUND, true),
        ]
    }

    #[test]
    fn every_function_of_the_new_module_runs() {
        let [mut plain, mut jit, mut bound] = machines();
        let mut was_bound = [false; 2];
        for step in 0..400 {
            let budget = [1, 7, 90, 333, 1_000, 5_000][step % 6];
            for m in [&mut plain, &mut jit, &mut bound] {
                assert_eq!(m.run(budget), Stop::Budget);
            }
            assert_same_state(&jit, &plain, &format!("JIT, step {step}"));
            assert_same_state(&bound, &plain, &format!("bound, step {step}"));
            let [first, second, third] = [11, 12, 13].map(|r| plain.cpu.gpr[r]);
            // At most one call apart.
            assert!(first - second <= 100 && second - third <= 100, "{step}");
            was_bound[usize::from(bound.code.at(MODULE).is_some())] = true;
        }
        let rounds = plain.cpu.gpr[4];
        assert!(rounds > 1_000, "{rounds}");
        // Half of the rounds ran each module.
        assert!(plain.cpu.gpr[13] > 45 * rounds && plain.cpu.gpr[13] < 55 * rounds);
        assert!(jit.jit_stats().blocks_compiled > 5);
        assert_eq!(was_bound, [true; 2], "the section binds and unbinds");
    }

    #[test]
    fn a_restored_state_goes_on_as_the_uninterrupted_run() {
        let attach = |m: &mut Machine| {
            let hardware = crate::HardwareConfig::default();
            m.attach_gamecube(hardware, vec![], None, crate::hw::SilentHost);
        };
        for (at, mut m) in machines().into_iter().enumerate() {
            attach(&mut m);
            for round in 0..24 {
                // Also in the middle of a copy, with old lines remembered.
                assert_eq!(m.run(1_237), Stop::Budget);
                let state = m.save_state().unwrap();
                let mut resumed = machines().into_iter().nth(at).unwrap();
                attach(&mut resumed);
                resumed.restore_state(&state).unwrap();
                for budget in [1, 500, 9_000] {
                    assert_eq!(resumed.run(budget), Stop::Budget);
                    assert_eq!(m.run(budget), Stop::Budget);
                    assert_same_state(&resumed, &m, &format!("machine {at}, round {round}"));
                }
            }
        }
    }
}
