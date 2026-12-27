use super::*;

#[test]
fn floating_arithmetic_opcodes_and_lane_placement() {
    for profile in [Profile::GameCube, Profile::Wii] {
        let mut m = Machine::new(Config::new(profile), NullBus);
        m.cpu.msr = ppc::MSR_FP;
        m.write_spr(920, ppc::HID2_PSE).unwrap();
        if profile == Profile::Wii {
            m.write_spr(1011, 0x0108_0000).unwrap();
        }
        m.cpu.fpr[4] = [8.0f64, -6.0].map(f64::to_bits);
        m.cpu.fpr[5] = [2.0f64, 3.0].map(f64::to_bits);
        m.cpu.fpr[6] = [4.0f64, -2.0].map(f64::to_bits);

        // Hand calculation, with A=[8,-6], B=[2,3], C=[4,-2].
        for (xo, b, c, values) in [
            (18, 5, 0, [4., -2.]),    // divide
            (20, 5, 0, [6., -9.]),    // subtract
            (21, 5, 0, [10., -3.]),   // add
            (25, 0, 6, [32., 12.]),   // multiply
            (28, 5, 6, [30., 9.]),    // A*C - B
            (29, 5, 6, [34., 15.]),   // A*C + B
            (30, 5, 6, [-30., -9.]),  // -(A*C - B)
            (31, 5, 6, [-34., -15.]), // -(A*C + B)
        ] {
            for major in [4, 59, 63] {
                m.cpu.fpr[3] = [0, 0x7ff8_0000_0000_4242];
                m.cpu.fpscr = 0;
                m.cpu.cr = u32::MAX;
                op(&mut m, f(major, 3, 4, b, c, xo, true)).unwrap();
                let [p0, p1] = values.map(f64::to_bits);
                assert_eq!(
                    m.cpu.fpr[3],
                    [
                        p0,
                        match major {
                            4 => p1,
                            59 => p0,
                            _ => 0x7ff8_0000_0000_4242,
                        }
                    ],
                    "major {major}, XO {xo}"
                );
                assert_eq!(m.cpu.cr, 0xf0ff_ffff);
                assert_eq!(m.cpu.fpscr, if p0 >> 63 == 0 { 0x4000 } else { 0x8000 });
            }
        }

        for (xo, b, values) in [
            (10, 5, [11., -2.]),  // ps_sum0: A0+B1, C1
            (11, 5, [4., 11.]),   // ps_sum1: C0, A0+B1
            (12, 0, [32., -24.]), // ps_muls0
            (13, 0, [-16., 12.]), // ps_muls1
            (14, 5, [34., -21.]), // ps_madds0
            (15, 5, [-14., 15.]), // ps_madds1
            (528, 5, [8., 2.]),   // ps_merge00
            (560, 5, [8., 3.]),   // ps_merge01
            (592, 5, [-6., 2.]),  // ps_merge10
            (624, 5, [-6., 3.]),  // ps_merge11
        ] {
            let c = if xo < 32 { 6 } else { 0 };
            op(&mut m, f(4, 3, 4, b, c, xo, true)).unwrap();
            assert_eq!(m.cpu.fpr[3], values.map(f64::to_bits), "XO {xo}");
        }

        // Only the computed lane classifies ps_sum1. C0 is positive; A0+B1 is negative.
        m.cpu.fpr[5][1] = (-12f64).to_bits();
        op(&mut m, f(4, 3, 4, 5, 6, 11, true)).unwrap();
        assert_eq!(m.cpu.fpr[3], [4f64.to_bits(), (-4f64).to_bits()]);
        assert_eq!(m.cpu.fpscr >> 12 & 31, 8);
    }
}

#[test]
fn floating_moves_status_access_and_exact_signed_zeros() {
    let mut m = machine();
    m.cpu.msr = ppc::MSR_FP;
    m.cpu.spr[920] = ppc::HID2_PSE;
    m.cpu.fpr[5] = [0x8000_0000_0000_0000, 0x7ff0_0000_0000_1234]; // -0, sNaN
    for (xo, expected) in [
        (72, [0x8000_0000_0000_0000, 0x7ff0_0000_0000_1234]), // mr
        (40, [0x0000_0000_0000_0000, 0xfff0_0000_0000_1234]), // neg
        (264, [0x0000_0000_0000_0000, 0x7ff0_0000_0000_1234]), // abs
        (136, [0x8000_0000_0000_0000, 0xfff0_0000_0000_1234]), // nabs
    ] {
        for major in [4, 63] {
            m.cpu.fpr[3] = [0, 0x1234];
            m.cpu.fpscr = 0x8000_0000;
            m.cpu.cr = 0x1357_9bdf;
            op(&mut m, f(major, 3, 0, 5, 0, xo, true)).unwrap();
            assert_eq!(
                m.cpu.fpr[3],
                [expected[0], if major == 4 { expected[1] } else { 0x1234 }]
            );
            assert_eq!(m.cpu.fpscr, 0x8000_0000); // No invalid exception on a move.
            assert_eq!(m.cpu.cr, 0x1857_9bdf);
        }
    }
    m.cpu.fpr[4] = [(-0.0f64).to_bits(), 0x7ff8_0000_0000_0042];
    m.cpu.fpr[5] = [2f64.to_bits(), 3f64.to_bits()];
    m.cpu.fpr[6] = [4f64.to_bits(), 5f64.to_bits()];
    op(&mut m, f(4, 3, 4, 5, 6, 23, true)).unwrap(); // ps_sel: -0 selects C, NaN selects B
    assert_eq!(m.cpu.fpr[3], [4f64.to_bits(), 3f64.to_bits()]);
    m.cpu.fpr[3][1] = 0xaabb;
    op(&mut m, f(63, 3, 4, 5, 6, 23, true)).unwrap(); // fsel
    assert_eq!(m.cpu.fpr[3], [4f64.to_bits(), 0xaabb]);

    // Exact cancellation produces -0 only when directed toward -infinity.
    m.cpu.fpr[4][0] = 2f64.to_bits();
    m.cpu.fpr[5][0] = (-2f64).to_bits();
    for rn in 0..=3 {
        m.cpu.fpscr = rn;
        op(&mut m, f(59, 3, 4, 5, 0, 21, true)).unwrap();
        let z = u64::from(rn == 3) << 63;
        assert_eq!(m.cpu.fpr[3], [z; 2]);
        assert_eq!(m.cpu.fpscr, rn | if rn == 3 { 0x12000 } else { 0x2000 });
    }

    m.cpu.fpscr = 0;
    m.cpu.cr = 0;
    op(&mut m, f(63, 3, 0, 0, 0, 38, true)).unwrap(); // mtfsb1. OX also sets FX
    assert_eq!(m.cpu.fpscr, 0x9000_0000);
    assert_eq!(m.cpu.cr, 0x0900_0000);
    op(&mut m, f(63, 3, 0, 0, 0, 70, true)).unwrap(); // mtfsb0. OX, FX stays set
    assert_eq!(m.cpu.fpscr, 0x8000_0000);
    op(&mut m, f(63, 7 << 2, 0, 3 << 1, 0, 134, true)).unwrap(); // mtfsfi. field 7, RN=3
    assert_eq!(m.cpu.fpscr, 0x8000_0003);
    m.cpu.fpr[4][0] = 0x1234_5678_3fff_ffff;
    op(&mut m, 63 << 26 | 0x80 << 17 | 4 << 11 | 711 << 1 | 1).unwrap(); // mtfsf. field 0
    assert_eq!(m.cpu.fpscr, 0x1000_0003); // Derived VX/FEX cannot be written directly.
    m.cpu.fpr[3][1] = 0xaabb;
    op(&mut m, f(63, 3, 0, 0, 0, 583, true)).unwrap(); // mffs.
    assert_eq!(m.cpu.fpr[3][0] as u32, 0x1000_0003);
    assert_eq!(m.cpu.fpr[3][1], 0xaabb);
    assert_eq!(m.cpu.cr >> 24 & 15, 1);
    op(&mut m, f(63, 5 << 2, 0, 0, 0, 64, false)).unwrap(); // mcrfs CR5, FPSCR field 0
    assert_eq!(m.cpu.cr >> 8 & 15, 1);
    assert_eq!(m.cpu.fpscr, 3);
}

#[test]
fn comparisons_distinguish_quiet_signaling_ordered_and_lane() {
    let mut m = machine();
    m.cpu.msr = ppc::MSR_FP;
    m.cpu.spr[920] = ppc::HID2_PSE;
    for (major, xo, lane, ordered) in [
        (63, 0, 0, false),
        (63, 32, 0, true),
        (4, 0, 0, false),
        (4, 32, 0, true),
        (4, 64, 1, false),
        (4, 96, 1, true),
    ] {
        let word = f(major, 2 << 2, 4, 5, 0, xo, false);
        for (bits, enables, comparison, causes) in [
            (1f64.to_bits(), 0, 8, 0),
            (2f64.to_bits(), 0, 2, 0),
            (3f64.to_bits(), 0, 4, 0),
            (
                0x7ff8_0000_0000_1234,
                0,
                1,
                if ordered { 0xa008_0000 } else { 0 },
            ),
            (
                0x7ff0_0000_0000_1234,
                0,
                1,
                if ordered { 0xa108_0000 } else { 0xa100_0000 },
            ),
            (0x7ff0_0000_0000_1234, 0x80, 1, 0xe100_0000),
        ] {
            m.cpu.fpr[4] = [4f64.to_bits(); 2];
            m.cpu.fpr[4][lane] = bits;
            m.cpu.fpr[5] = [2f64.to_bits(); 2];
            m.cpu.fpscr = enables;
            m.cpu.cr = 0xf0e0_d0c0;
            op(&mut m, word).unwrap();
            assert_eq!(m.cpu.cr, 0xf000_d0c0 | comparison << 20);
            assert_eq!(m.cpu.fpscr, causes | comparison << 12 | enables);
        }
    }
}

#[test]
fn rounding_conversion_inexact_flags_and_enabled_exceptions() {
    let mut m = machine();
    m.cpu.msr = ppc::MSR_FP;
    m.cpu.spr[920] = ppc::HID2_PSE;
    let preserved = 0x0123_4567_89ab_cdef;
    for (rn, expected) in [(0, [2, -2]), (1, [2, -2]), (2, [3, -2]), (3, [2, -3])] {
        for (lane_sign, source) in [2.5f64, -2.5].into_iter().enumerate() {
            for xo in [14, 15] {
                m.cpu.fpscr = rn;
                m.cpu.fpr[3][1] = preserved;
                m.cpu.fpr[5][0] = source.to_bits();
                op(&mut m, f(63, 3, 0, 5, 0, xo, true)).unwrap();
                let value: i32 = if xo == 15 {
                    [2, -2][lane_sign]
                } else {
                    expected[lane_sign]
                };
                assert_eq!(
                    m.cpu.fpr[3],
                    [0xfff8_0000_0000_0000 | u64::from(value as u32), preserved]
                );
                assert_eq!(
                    m.cpu.fpscr,
                    0x8202_0000
                        | if value.unsigned_abs() == 3 {
                            0x40000
                        } else {
                            0
                        }
                        | rn
                );
                assert_eq!(m.cpu.cr >> 24 & 15, 8);
            }
        }
    }
    for xo in [14, 15] {
        for (source, integer) in [
            (f64::INFINITY, 0x7fff_ffff),
            (f64::NEG_INFINITY, 0x8000_0000),
            (2147483648., 0x7fff_ffff),
            (-2147483649., 0x8000_0000),
            (f64::NAN, 0x8000_0000),
        ] {
            m.cpu.fpr[5][0] = source.to_bits();
            for (enable, trap) in [(0, false), (0x80, false), (0x80, true)] {
                m.cpu.msr = ppc::MSR_FP | if trap { 0x800 } else { 0 };
                m.cpu.fpscr = enable;
                m.cpu.fpr[3] = [preserved, preserved];
                let result = op(&mut m, f(63, 3, 0, 5, 0, xo, true));
                assert_eq!(
                    result,
                    if trap {
                        Err(Fault::Program(0x0010_0000).into())
                    } else {
                        Ok(())
                    }
                );
                assert_eq!(
                    m.cpu.fpr[3][0],
                    if enable == 0 {
                        0xfff8_0000_0000_0000 | integer
                    } else {
                        preserved
                    }
                );
                assert_eq!(m.cpu.fpr[3][1], preserved);
                assert_eq!(
                    m.cpu.fpscr,
                    if enable == 0 {
                        0xa000_0100
                    } else {
                        0xe000_0180
                    }
                );
            }
        }
    }

    m.cpu.msr = ppc::MSR_FP;
    m.cpu.fpr[5][0] = (1.0 + 2f64.powi(-24)).to_bits(); // halfway between adjacent singles
    for (rn, lane0, fr) in [
        (0, 0x3ff0_0000_0000_0000, 0),
        (1, 0x3ff0_0000_0000_0000, 0),
        (2, 0x3ff0_0000_2000_0000, 0x40000),
        (3, 0x3ff0_0000_0000_0000, 0),
    ] {
        m.cpu.fpscr = rn;
        op(&mut m, f(63, 3, 0, 5, 0, 12, true)).unwrap(); // frsp.
        assert_eq!(m.cpu.fpr[3], [lane0; 2]);
        assert_eq!(m.cpu.fpscr, 0x8202_4000 | fr | rn);
    }
}

#[test]
fn estimates_nan_precedence_and_sticky_floating_causes() {
    let mut m = machine();
    m.cpu.msr = ppc::MSR_FP;
    m.cpu.spr[920] = ppc::HID2_PSE;
    m.cpu.fpr[5] = [4f64, 16.].map(f64::to_bits);
    for (major, xo, expected) in [
        (59, 24, [0.25, 0.25]),
        (4, 24, [0.25, 0.0625]),
        (63, 26, [0.5, 16.]),
        (4, 26, [0.5, 0.25]),
    ] {
        m.cpu.fpscr = 0;
        m.cpu.fpr[3] = m.cpu.fpr[5];
        op(&mut m, f(major, 3, 0, 5, 0, xo, true)).unwrap();
        assert_eq!(m.cpu.fpr[3], expected.map(f64::to_bits));
        assert_eq!(m.cpu.fpscr, 0x4000);
    }
    m.cpu.fpr[5] = [3f64, 2.].map(f64::to_bits);
    for xo in [24, 26] {
        op(&mut m, f(4, 3, 0, 5, 0, xo, true)).unwrap();
        let expected = if xo == 24 {
            [1.0 / 3., 0.5]
        } else {
            [0.5773502691896257, std::f64::consts::FRAC_1_SQRT_2]
        };
        for (bits, estimate) in m.cpu.fpr[3].into_iter().zip(expected) {
            let actual = f64::from_bits(bits);
            assert_eq!(f64::from(actual as f32), actual); // Single-precision result.
            assert!((actual - estimate).abs() <= estimate / 4096.);
        }
        assert_eq!(m.cpu.fpscr & 0x0206_0000, 0);
    }
    m.cpu.fpr[5] = [(-0.0f64).to_bits(), (-1f64).to_bits()];
    m.cpu.fpscr = 0;
    op(&mut m, f(4, 3, 0, 5, 0, 26, true)).unwrap();
    assert_eq!(
        m.cpu.fpr[3],
        [f64::NEG_INFINITY.to_bits(), 0x7ff8_0000_0000_0000]
    );
    assert_eq!(m.cpu.fpscr, 0xa400_9200); // Either lane sets a cause, but only ps0 selects FPRF.
    assert_eq!(m.cpu.cr >> 24 & 15, 10);

    m.cpu.fpr[4][0] = 0xfff8_0000_0000_4444;
    m.cpu.fpr[5][0] = 0x7ff0_0000_0000_4321;
    m.cpu.fpr[6][0] = 3f64.to_bits();
    m.cpu.fpscr = 0;
    op(&mut m, f(63, 3, 4, 5, 6, 31, true)).unwrap(); // Negative fused form preserves NaN sign and payload.
    assert_eq!(m.cpu.fpr[3][0], 0xfff8_0000_0000_4444);
    assert_eq!(m.cpu.fpscr, 0xa101_1000); // Signaling input still sets VXSNAN.
    m.cpu.fpr[4][0] = 2f64.to_bits();
    m.cpu.fpr[5][0] = 3f64.to_bits();
    op(&mut m, f(63, 3, 4, 5, 0, 21, true)).unwrap();
    assert_eq!(m.cpu.fpr[3][0], 5f64.to_bits());
    assert_eq!(m.cpu.fpscr, 0xa100_4000); // Classification changes while summary and cause remain set.
}

#[test]
fn single_precision_underflow_overflow_and_divide_by_zero_flags() {
    let mut m = machine();
    m.cpu.msr = ppc::MSR_FP;
    m.cpu.spr[920] = ppc::HID2_PSE;
    let fmul = f(59, 3, 4, 0, 6, 25, true);
    m.cpu.fpr[4][0] = 2f64.powi(-126).to_bits();
    m.cpu.fpr[6][0] = 0.5f64.to_bits();
    op(&mut m, fmul).unwrap(); // Exact subnormal, no exception.
    assert_eq!(m.cpu.fpr[3], [2f64.powi(-127).to_bits(); 2]);
    assert_eq!(m.cpu.fpscr, 0x0001_4000);
    m.cpu.fpscr = 0;
    m.cpu.fpr[6][0] = 2f64.powi(-24).to_bits();
    op(&mut m, fmul).unwrap(); // 2^-150 is halfway between zero and the smallest subnormal.
    assert_eq!(m.cpu.fpr[3], [0; 2]);
    assert_eq!(m.cpu.fpscr, 0x8a02_2000); // FX, UX, XX, FI, FPRF(+zero)

    let max = f64::from(f32::MAX).to_bits();
    m.cpu.fpr[4][0] = max;
    m.cpu.fpr[6][0] = 2f64.to_bits();
    m.cpu.fpscr = 0;
    op(&mut m, fmul).unwrap();
    assert_eq!(m.cpu.fpr[3], [f64::INFINITY.to_bits(); 2]);
    assert_eq!(m.cpu.fpscr, 0x9206_5000); // FX, OX, XX, FR, FI, FPRF(+infinity)
    assert_eq!(m.cpu.cr >> 24 & 15, 9);

    m.cpu.fpscr = 0x10; // ZE (manual FPSCR bit 27)
    m.cpu.fpr[4][0] = 2f64.to_bits();
    m.cpu.fpr[5][0] = (-0.0f64).to_bits();
    let previous = m.cpu.fpr[3];
    op(&mut m, f(59, 3, 4, 5, 0, 18, true)).unwrap();
    assert_eq!(m.cpu.fpr[3], previous);
    assert_eq!(m.cpu.fpscr, 0xc400_0010);
    assert_eq!(m.cpu.cr >> 24 & 15, 12);
}

#[test]
fn enabled_range_exceptions_write_scaled_result_even_with_precise_traps() {
    let mut m = machine();
    m.cpu.spr[920] = ppc::HID2_PSE;
    let sentinel = 0x0123_4567_89ab_cdef;
    for (major, left, right, enable, expected, flags) in [
        (63, f64::MAX, 2., 0x40, 0x1fff_ffff_ffff_ffff, 0xd000_4000), // (2-2^-52) * 2^-512
        (
            59,
            f64::from(f32::MAX),
            2.,
            0x40,
            0x3bff_ffff_e000_0000,
            0xd000_4000,
        ), // (2-2^-23) * 2^-64
        (
            63,
            f64::MIN_POSITIVE,
            0.5,
            0x20,
            0x6000_0000_0000_0000,
            0xc800_4000,
        ), // 2^513
        (
            59,
            f64::from(f32::MIN_POSITIVE),
            2f64.powi(-24),
            0x20,
            0x4290_0000_0000_0000,
            0xc800_4000,
        ), // 2^42
        (
            4,
            f64::from(f32::MAX),
            2.,
            0x40,
            0x3bff_ffff_e000_0000,
            0xd000_4000,
        ),
    ] {
        for precise in [false, true] {
            m.cpu.msr = ppc::MSR_FP | if precise { 0x900 } else { 0 };
            m.cpu.fpscr = enable;
            m.cpu.fpr[4] = [left.to_bits(), 3f64.to_bits()];
            m.cpu.fpr[6] = [right.to_bits(), 2f64.to_bits()];
            m.cpu.fpr[3] = [sentinel; 2];
            let result = op(&mut m, f(major, 3, 4, 0, 6, 25, true));
            assert_eq!(
                result,
                if precise {
                    Err(Fault::Program(0x0010_0000).into())
                } else {
                    Ok(())
                }
            );
            assert_eq!(
                m.cpu.fpr[3],
                [
                    expected,
                    match major {
                        4 => 6f64.to_bits(),
                        59 => expected,
                        _ => sentinel,
                    }
                ]
            );
            assert_eq!(m.cpu.fpscr, flags | enable);
            assert_eq!(m.cpu.cr >> 24 & 15, flags >> 28);
        }
    }
}
