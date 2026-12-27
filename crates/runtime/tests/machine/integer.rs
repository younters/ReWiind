use super::*;

#[test]
fn every_carrying_operation_and_arithmetic_right_shift() {
    let mut m = machine();
    // Extended add includes CA; extended subtract is ~RA + RB + CA.
    for (xo, a, b, carry_in, expected, carry_out) in [
        (10, u32::MAX, 1, false, 0, true),   // addc
        (138, u32::MAX, 0, true, 0, true),   // adde
        (234, 1, 0, false, 0, true),         // addme
        (202, u32::MAX, 0, true, 0, true),   // addze
        (8, 1, 0, true, u32::MAX, false),    // subfc (ignores carry in)
        (136, 1, 1, false, u32::MAX, false), // subfe
        (232, u32::MAX, 0, true, 0, true),   // subfme
        (200, 0, 0, true, 0, true),          // subfze
    ] {
        m.cpu.gpr[4] = a;
        m.cpu.gpr[5] = b;
        m.cpu.xer = 0x8000_0049 | (u32::from(carry_in) << 29);
        let rb = if matches!(xo, 10 | 138 | 8 | 136) {
            5
        } else {
            0
        };
        op(&mut m, x(3, 4, rb, xo, true)).unwrap();
        assert_eq!(m.cpu.gpr[3], expected, "XO {xo}");
        assert_eq!(
            m.cpu.xer,
            0x8000_0049 | (u32::from(carry_out) << 29),
            "XO {xo}"
        );
        assert_eq!(m.cpu.cr >> 28, if expected == 0 { 3 } else { 9 });
    }
    for (opcode, source, value, result, carry) in [
        (8, 1, 0, u32::MAX, 0), // subfic
        (8, 1, 1, 0, 1),
        (12, u32::MAX, 1, 0, 1), // addic
        (12, 1, 1, 2, 0),
        (13, u32::MAX, 1, 0, 1), // addic.
        (13, 1, 1, 2, 0),
    ] {
        m.cpu.gpr[4] = source;
        m.cpu.xer = 0x8000_0000;
        m.cpu.cr = 0x0123_4567;
        op(&mut m, d(opcode, 3, 4, value)).unwrap();
        assert_eq!(m.cpu.gpr[3], result);
        assert_eq!(m.cpu.xer, 0x8000_0000 | carry << 29);
        assert_eq!(
            m.cpu.cr >> 28,
            if opcode != 13 {
                0
            } else if result == 0 {
                3
            } else {
                5
            }
        );
    }
    for (source, shift, expected, carry) in [
        (0x8000_0000, 1, 0xc000_0000, 0),
        (0x8000_0001, 1, 0xc000_0000, 1),
        (0x8000_0001, 0, 0x8000_0001, 0),
        (0x8000_0000, 31, u32::MAX, 0),
        (0x8000_0000, 32, u32::MAX, 1),
        (0x7fff_ffff, 63, 0, 0),
        (0x8000_0001, 64, 0x8000_0001, 0),
    ] {
        m.cpu.gpr[4] = source;
        m.cpu.gpr[5] = shift;
        let mut forms = vec![x(4, 3, 5, 792, true)]; // sraw.
        if shift < 32 {
            forms.push(x(4, 3, shift, 824, true)); // srawi.
        }
        for instruction in forms {
            m.cpu.xer = 0x8000_0030;
            op(&mut m, instruction).unwrap();
            assert_eq!(m.cpu.gpr[3], expected);
            assert_eq!(m.cpu.xer, 0x8000_0030 | carry << 29);
            assert_eq!(m.cpu.cr >> 28, if expected == 0 { 3 } else { 9 });
        }
    }
}

#[test]
fn every_overflow_form_sets_ov_and_preserves_sticky_so() {
    let mut m = machine();
    let min = 0x8000_0000;
    let max = 0x7fff_ffff;
    // Each overflow column was evaluated over mathematical integers, then truncated
    // to a word. For DIVW(U) the exceptional result is fixed by the specification.
    for (xo, a, b, carry, overflow, normal) in [
        (266, max, 1, 0, min, 3),              // add
        (10, max, 1, 0, min, 3),               // addc
        (138, max, 0, 1, min, 4),              // adde
        (234, min, 0, 0, max, 2),              // addme
        (202, max, 0, 1, min, 3),              // addze
        (40, u32::MAX, max, 0, min, u32::MAX), // subf
        (8, u32::MAX, max, 0, min, u32::MAX),  // subfc
        (136, min, 0, 1, min, u32::MAX),       // subfe
        (232, max, 0, 0, max, 0xffff_fffd),    // subfme
        (200, min, 0, 1, min, 0xffff_fffe),    // subfze
        (104, min, 0, 0, min, 0xffff_fffe),    // neg
        (235, max, 2, 0, 0xffff_fffe, 2),      // mullw
        (491, min, u32::MAX, 0, u32::MAX, 2),  // divw
        (459, 9, 0, 0, 0, 2),                  // divwu
    ] {
        let rb = if matches!(xo, 234 | 202 | 232 | 200 | 104) {
            0
        } else {
            5
        };
        for record in [false, true] {
            m.cpu.gpr[4] = a;
            m.cpu.gpr[5] = b;
            m.cpu.xer = carry << 29;
            m.cpu.cr = 0xf123_4567;
            let instruction = x(3, 4, rb, xo + 512, record);
            op(&mut m, instruction).unwrap();
            assert_eq!(m.cpu.gpr[3], overflow, "XO {xo}");
            assert_eq!(m.cpu.xer >> 30, 3, "XO {xo}");
            assert_eq!(m.cpu.cr, cr_after_record(record, overflow), "XO {xo}");

            m.cpu.gpr[4] = 2;
            m.cpu.gpr[5] = 1;
            m.cpu.xer |= 0x2000_0000;
            op(&mut m, instruction).unwrap();
            assert_eq!(m.cpu.gpr[3], normal, "XO {xo}");
            assert_eq!(m.cpu.xer >> 30, 2, "XO {xo}");
            assert_eq!(m.cpu.cr, cr_after_record(record, normal), "XO {xo}");

            m.cpu.xer = 0xe000_0000;
            op(&mut m, x(3, 4, rb, xo, record)).unwrap();
            assert_eq!(m.cpu.gpr[3], normal, "XO {xo} without OE");
            assert_eq!(m.cpu.xer >> 30, 3, "XO {xo} without OE");
            assert_eq!(m.cpu.cr, cr_after_record(record, normal), "XO {xo}");
        }
    }
}

fn cr_after_record(record: bool, result: u32) -> u32 {
    let field = if !record {
        15
    } else if result == 0 {
        3
    } else if result >> 31 != 0 {
        9
    } else {
        5
    };
    field << 28 | 0x0123_4567
}

#[test]
fn integer_logical_shifts_extends_multiply_and_rotate() {
    let mut m = machine();
    let a = 0xf0f0_00ff;
    let b = 0x0ff0_f000;
    for (xo, rhs, expected) in [
        (28, b, a & b),
        (60, b, a & !b),
        (444, b, a | b),
        (412, b, a | !b),
        (316, b, a ^ b),
        (284, b, !(a ^ b)),
        (476, b, !(a & b)),
        (124, b, !(a | b)),
        (24, 4, 0x0f00_0ff0),
        (24, 32, 0),
        (536, 4, 0x0f0f_000f),
        (536, 33, 0),
        (922, 0, 0xffff_ff80),
        (954, 0, u32::MAX),
        (26, 0, 0),
    ] {
        let unary = matches!(xo, 922 | 954 | 26);
        m.cpu.gpr[4] = match xo {
            922 => 0xff80,
            954 => 0xffff,
            _ => a,
        };
        m.cpu.gpr[5] = rhs;
        for record in [false, true] {
            m.cpu.xer = 0xe000_0000;
            m.cpu.cr = 0xf123_4567;
            op(&mut m, x(4, 3, if unary { 0 } else { 5 }, xo, record)).unwrap();
            assert_eq!(m.cpu.gpr[3], expected, "XO {xo}");
            assert_eq!(m.cpu.cr, cr_after_record(record, expected));
            assert_eq!(m.cpu.xer, 0xe000_0000);
        }
    }

    m.cpu.gpr[4] = a;
    for (opcode, expected) in [
        (24, 0xf0f0_81ff),
        (25, 0xf1f0_00ff),
        (26, 0xf0f0_81ff),
        (27, 0x71f0_00ff),
        (28, 0),
        (29, 0x8000_0000),
    ] {
        let expected = if opcode == 29 {
            a & 0x8100_0000
        } else {
            expected
        };
        m.cpu.xer = 0x8000_0000;
        m.cpu.cr = 0xf123_4567;
        op(&mut m, d(opcode, 4, 3, 0x8100)).unwrap();
        assert_eq!(m.cpu.gpr[3], expected, "opcode {opcode}");
        assert_eq!(m.cpu.cr, cr_after_record(opcode >= 28, expected));
    }

    m.cpu.gpr[4] = 0x1234_5678;
    m.cpu.gpr[8] = 8;
    for (opcode, mask_end, expected) in [
        (20, 15, 0xaa56_cc33), // insert the rotated byte into bits 8:15
        (21, 15, 0x0056_0000),
        (23, 15, 0x0056_0000),
        (21, 3, 0x3056_7812), // wrapped mask covers bits 8:31 and 0:3
    ] {
        m.cpu.gpr[3] = 0xaa55_cc33;
        m.cpu.cr = 0xf123_4567;
        op(
            &mut m,
            d(opcode, 4, 3, 8 << 11 | 8 << 6 | mask_end << 1 | 1),
        )
        .unwrap();
        assert_eq!(m.cpu.gpr[3], expected);
        assert_eq!(m.cpu.cr, cr_after_record(true, expected));
    }

    m.cpu.gpr[4] = u32::MAX;
    m.cpu.gpr[5] = 2;
    for (xo, expected) in [
        (75, u32::MAX),
        (11, 1),
        (235, 0xffff_fffe),
        (491, 0),
        (459, 0x7fff_ffff),
    ] {
        op(&mut m, x(3, 4, 5, xo, true)).unwrap();
        assert_eq!(m.cpu.gpr[3], expected, "XO {xo}");
        assert_eq!(m.cpu.cr, cr_after_record(true, expected));
    }

    m.cpu.gpr[0] = 100;
    op(&mut m, d(14, 3, 0, -3)).unwrap();
    assert_eq!(m.cpu.gpr[3], 0xffff_fffd);
    op(&mut m, d(15, 3, 0, -3)).unwrap();
    assert_eq!(m.cpu.gpr[3], 0xfffd_0000);
    op(&mut m, d(7, 3, 0, -3)).unwrap();
    assert_eq!(m.cpu.gpr[3], (-300i32) as u32);
}

#[test]
fn condition_register_boolean_compare_and_branch_forms() {
    let mut m = machine();
    for xo in [257, 129, 289, 225, 33, 449, 417, 193] {
        for a in [false, true] {
            for b in [false, true] {
                let expected = match xo {
                    257 => a && b,
                    129 => a && !b,
                    289 => a == b,
                    225 => !(a && b),
                    33 => !(a || b),
                    449 => a || b,
                    417 => a || !b,
                    193 => a != b,
                    _ => unreachable!(),
                };
                let inputs = u32::from(a) << 31 | u32::from(b) << 27;
                m.cpu.cr = inputs | 1;
                op(&mut m, 19 << 26 | 5 << 21 | 4 << 11 | xo << 1).unwrap();
                assert_eq!(m.cpu.cr, inputs | u32::from(expected) << 26 | 1);
            }
        }
    }

    m.cpu.cr = 0x1234_5678;
    m.cpu.xer = 0xe000_0037;
    op(&mut m, 19 << 26 | 3 << 23 | 7 << 18).unwrap(); // mcrf CR3,CR7
    assert_eq!(m.cpu.cr, 0x1238_5678);
    op(&mut m, x(2 << 2, 0, 0, 512, false)).unwrap(); // mcrxr CR2
    assert_eq!(m.cpu.cr, 0x12e8_5678);
    assert_eq!(m.cpu.xer, 0x37);
    op(&mut m, x(3, 0, 0, 19, false)).unwrap(); // mfcr
    assert_eq!(m.cpu.gpr[3], 0x12e8_5678);
    m.cpu.gpr[3] = 0xabcd_ef09;
    op(&mut m, 31 << 26 | 3 << 21 | 0x81 << 12 | 144 << 1).unwrap(); // mtcrf
    assert_eq!(m.cpu.cr, 0xa2e8_5679);

    m.cpu.gpr[4] = u32::MAX;
    m.cpu.gpr[5] = 1;
    m.cpu.xer = 0x8000_0000;
    for (word, expected) in [
        (x(6 << 2, 4, 5, 0, false), 9),  // cmpw
        (x(6 << 2, 4, 5, 32, false), 5), // cmplw
        (d(11, 6 << 2, 4, -1), 3),       // cmpwi
        (d(10, 6 << 2, 4, 0xffff), 5),   // cmplwi
    ] {
        op(&mut m, word).unwrap();
        assert_eq!(m.cpu.cr >> 4 & 15, expected);
    }
    assert_eq!(op(&mut m, x(16, 4, 5, 4, false)), Err(ppc::TRAP.into())); // tw LT
    op(&mut m, d(3, 8, 4, 1)).unwrap(); // twi GT is false

    m.cpu.pc = 0x1000;
    op(&mut m, branch(0x1000, 0x1020, true)).unwrap();
    assert_eq!((m.cpu.pc, m.cpu.lr), (0x1020, 0x1004));
    op(&mut m, 0x4800_2002).unwrap(); // ba 0x2000
    assert_eq!(m.cpu.pc, 0x2000);
    m.cpu.ctr = 2;
    op(&mut m, bc(0x2000, 0x2000, 16, 0)).unwrap(); // bdnz
    assert_eq!((m.cpu.pc, m.cpu.ctr), (0x2000, 1));
    op(&mut m, bc(0x2000, 0x2000, 16, 0)).unwrap();
    assert_eq!((m.cpu.pc, m.cpu.ctr), (0x2004, 0));
    m.cpu.lr = 0x3003;
    op(&mut m, 0x4e80_0021).unwrap(); // blrl uses old LR, then records return
    assert_eq!((m.cpu.pc, m.cpu.lr), (0x3000, 0x2008));
    m.cpu.ctr = 0x4003;
    op(&mut m, 0x4e80_0420).unwrap(); // bctr
    assert_eq!((m.cpu.pc, m.cpu.ctr), (0x4000, 0x4003));
}

#[test]
fn trap_options_distinguish_signed_unsigned_and_equality() {
    // Negative in signed comparisons, large positive in unsigned comparisons.
    let cases = [
        (16, -1, 1, true),
        (16, 1, -1, false),
        (8, 1, -1, true),
        (8, -1, 1, false),
        (4, -1, -1, true),
        (4, -1, 1, false),
        (2, 1, -1, true),
        (2, -1, 1, false),
        (1, -1, 1, true),
        (1, 1, -1, false),
        (0, 1, 1, false),
        (31, 1, 1, true),
    ];
    let mut m = machine();
    for (options, left, right, traps) in cases {
        for indexed in [false, true] {
            m.cpu.pc = 0x1000;
            m.cpu.gpr[4] = left as u32;
            m.cpu.gpr[5] = right as u32;
            let word = if indexed {
                x(options, 4, 5, 4, false)
            } else {
                d(3, options, 4, right)
            };
            assert_eq!(
                op(&mut m, word),
                if traps { Err(ppc::TRAP.into()) } else { Ok(()) }
            );
            if !traps {
                assert_eq!(m.cpu.pc, 0x1004);
            }
        }
    }
    m.cpu.pc = 0x1000;
    words(&mut m, 0x1000, &[d(3, 4, 4, 1)]);
    m.cpu.gpr[4] = 1;
    assert_eq!(m.run(1), Stop::Budget);
    assert_eq!(m.cpu.pc, 0x700);
    assert_eq!(m.last_exception.unwrap().srr0, 0x1000);
}

#[test]
fn linked_conditional_branches_update_lr_even_when_not_taken() {
    let mut m = machine();
    for taken in [false, true] {
        for (word, target) in [
            (0x4182_0011, 0x1010), // bcl when CR0[EQ] set
            (0x4182_2013, 0x2010), // bcla with an absolute target
            (0x4d82_0021, 0x3500), // bclrl with condition
            (0x4d82_0421, 0x4500), // bcctrl with condition
        ] {
            m.cpu.pc = 0x1000;
            m.cpu.cr = if taken { 0x2000_0000 } else { 0 };
            m.cpu.lr = 0x3503;
            m.cpu.ctr = 0x4503;
            op(&mut m, word).unwrap();
            assert_eq!(m.cpu.pc, if taken { target } else { 0x1004 });
            assert_eq!(m.cpu.lr, 0x1004);
            assert_eq!(m.cpu.ctr, 0x4503);
        }
    }
}

#[test]
fn emitted_integer_forms_match_the_reference() {
    let mut emitted = machine();
    let mut reference = machine();
    let operands = [
        0,
        1,
        2,
        31,
        32,
        63,
        64,
        0x7fff_ffff,
        0x8000_0000,
        0xffff_ffff,
    ];
    for (xo, rhs) in [
        (138, 5),
        (136, 5),
        (234, 0),
        (232, 0),
        (202, 0),
        (200, 0),
        (491, 5),
        (459, 5),
        (266, 5),
        (10, 5),
        (40, 5),
        (8, 5),
        (104, 0),
        (235, 5),
    ] {
        for oe in [false, true] {
            let word = x(4, 4, rhs, xo + u32::from(oe) * 512, oe);
            for a in operands {
                for b in operands {
                    for flags in 0..8 {
                        reference.cpu.gpr[4] = a;
                        reference.cpu.gpr[5] = b;
                        reference.cpu.xer = flags << 29 | 0x45;
                        reference.cpu.cr = 0x69ab_cdef;
                        emitted.cpu = reference.cpu.clone();
                        op(&mut reference, word).unwrap();
                        assert!(cpu_hot_path::integer(&mut emitted, word));
                        assert_eq!(
                            emitted.cpu, reference.cpu,
                            "{word:08x}, {a:08x}, {b:08x}, {flags}"
                        );
                    }
                }
            }
        }
    }

    for word in [x(4, 4, 5, 792, true), x(4, 4, 31, 824, true)] {
        for a in operands {
            for shift in 0..=64 {
                reference.cpu.gpr[4] = a;
                reference.cpu.gpr[5] = shift;
                reference.cpu.xer = ppc::XER_SO | (shift & 1) << 29;
                emitted.cpu = reference.cpu.clone();
                op(&mut reference, word).unwrap();
                assert!(cpu_hot_path::integer(&mut emitted, word));
                assert_eq!(emitted.cpu, reference.cpu, "{word:08x}, {a:08x}, {shift}");
            }
        }
    }
}

#[test]
fn emitted_time_base_reads_include_prior_region_cycles() {
    let mut emitted = machine();
    let mut reference = machine();
    for m in [&mut emitted, &mut reference] {
        m.write_spr(284, u32::MAX - 1).unwrap();
        m.write_spr(285, 0x0123_4567).unwrap();
        m.cpu.msr = ppc::MSR_PR;
        m.sync_region(36, 36);
    }
    for spr in [268, 269] {
        let word = x(4, spr & 31, spr >> 5, 371, false);
        cpu_hot_path::time_base(&mut emitted, word).unwrap();
        op(&mut reference, word).unwrap();
        assert_eq!(emitted.cpu, reference.cpu);
        assert_eq!(emitted.cpu.gpr[4], if spr == 268 { 1 } else { 0x0123_4568 });
    }
}
