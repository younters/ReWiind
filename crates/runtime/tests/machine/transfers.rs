use super::*;

fn forms(direct: u32, indexed: u32) -> [(u32, bool); 4] {
    [
        (d(direct, 3, 4, 8), false),
        (d(direct + 1, 3, 4, 8), true),
        (x(3, 4, 5, indexed, false), false),
        (x(3, 4, 5, indexed + 32, false), true),
    ]
}

#[test]
fn scalar_transfers_cover_displacements_indexes_updates_and_widths() {
    let mut m = machine();
    const BASE: u32 = 0x2000;
    const EFFECTIVE: u32 = BASE + 8;
    let bytes = [0x80, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde];
    m.write_physical(EFFECTIVE, &bytes).unwrap();
    m.cpu.gpr[5] = 8;
    for (direct, indexed, expected) in [
        (34, 87, 0x80),         // lbz
        (40, 279, 0x8012),      // lhz
        (42, 343, 0xffff_8012), // lha
        (32, 23, 0x8012_3456),  // lwz
    ] {
        for (instruction, update) in forms(direct, indexed) {
            m.cpu.gpr[4] = BASE;
            m.cpu.gpr[3] = u32::MAX;
            op(&mut m, instruction).unwrap();
            assert_eq!(m.cpu.gpr[3], expected, "{instruction:08x}");
            assert_eq!(m.cpu.gpr[4], if update { EFFECTIVE } else { BASE });
        }
    }
    for (direct, indexed, width, expected) in [
        (38, 215, 1, [0xdd, 0, 0, 0]),          // stb
        (44, 407, 2, [0xcc, 0xdd, 0, 0]),       // sth
        (36, 151, 4, [0xaa, 0xbb, 0xcc, 0xdd]), // stw
    ] {
        for (instruction, update) in forms(direct, indexed) {
            m.cpu.gpr[4] = BASE;
            m.cpu.gpr[3] = 0xaabb_ccdd;
            m.write_physical(EFFECTIVE, &bytes).unwrap();
            op(&mut m, instruction).unwrap();
            assert_eq!(m.ram(EFFECTIVE, width).unwrap(), &expected[..width]);
            assert_eq!(
                m.ram(EFFECTIVE + width as u32, 8 - width).unwrap(),
                &bytes[width..]
            );
            assert_eq!(m.cpu.gpr[4], if update { EFFECTIVE } else { BASE });
        }
    }
    assert_eq!(op(&mut m, d(33, 4, 4, 0)), Err(ppc::ILLEGAL.into()));
    assert_eq!(op(&mut m, d(37, 4, 0, 0)), Err(ppc::ILLEGAL.into()));

    // Update store can use its base as source. It stores the old base.
    m.cpu.gpr[4] = BASE;
    op(&mut m, d(37, 4, 4, 8)).unwrap();
    assert_eq!(m.ram(EFFECTIVE, 4).unwrap(), &BASE.to_be_bytes());
    assert_eq!(m.cpu.gpr[4], EFFECTIVE);
}

#[test]
fn reversed_multiple_string_and_transactional_transfers() {
    let mut m = machine();
    let bytes = [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0];
    m.write_physical(0x2000, &bytes).unwrap();
    m.cpu.gpr[4] = 0x1ffc;
    m.cpu.gpr[5] = 4;
    for (xo, expected) in [(790, 0x3412), (534, 0x7856_3412)] {
        op(&mut m, x(3, 4, 5, xo, false)).unwrap();
        assert_eq!(m.cpu.gpr[3], expected);
    }
    m.cpu.gpr[4] = 0x2ffc;
    m.cpu.gpr[3] = 0xdead_beef;
    op(&mut m, x(3, 4, 5, 918, false)).unwrap(); // sthbrx
    assert_eq!(m.ram(0x3000, 4).unwrap(), &[0xef, 0xbe, 0, 0]);
    op(&mut m, x(3, 4, 5, 662, false)).unwrap(); // stwbrx
    assert_eq!(m.ram(0x3000, 4).unwrap(), &[0xef, 0xbe, 0xad, 0xde]);

    m.cpu.gpr[4] = 0x2000;
    op(&mut m, d(46, 30, 4, 0)).unwrap(); // lmw
    assert_eq!(&m.cpu.gpr[30..], &[0x1234_5678, 0x9abc_def0]);
    op(&mut m, d(47, 30, 4, 0x1000)).unwrap(); // stmw
    assert_eq!(m.ram(0x3000, 8).unwrap(), &bytes);
    assert_eq!(
        op(&mut m, d(46, 30, 4, 1)),
        Err(Fault::Alignment(0x2001).into())
    );

    // Start in r31, wrap through r0, and clear the unfilled low bytes of the last word.
    m.cpu.gpr[0] = u32::MAX;
    op(&mut m, x(31, 4, 6, 597, false)).unwrap(); // lswi
    assert_eq!((m.cpu.gpr[31], m.cpu.gpr[0]), (0x1234_5678, 0x9abc_0000));
    op(&mut m, x(31, 4, 6, 725, false)).unwrap(); // stswi
    assert_eq!(m.ram(0x2000, 8).unwrap(), &bytes);
    m.cpu.xer = 6;
    m.cpu.gpr[5] = 1;
    op(&mut m, x(31, 4, 5, 533, false)).unwrap(); // lswx
    assert_eq!((m.cpu.gpr[31], m.cpu.gpr[0]), (0x3456_789a, 0xbcde_0000));
    m.cpu.gpr[4] = 0x3000;
    m.cpu.gpr[0] = 0x8765_4321;
    op(&mut m, x(31, 4, 5, 661, false)).unwrap(); // stswx
    assert_eq!(
        m.ram(0x3000, 8).unwrap(),
        &[0x12, 0x34, 0x56, 0x78, 0x9a, 0x87, 0x65, 0xf0]
    );

    m.cpu.msr = ppc::MSR_ME;
    m.cpu.gpr[4] = 0x017f_fffc; // last mapped word, followed by unmapped physical space
    m.write_physical(0x017f_fffc, &[1, 2, 3, 4]).unwrap();
    let registers = m.cpu.gpr;
    assert_eq!(
        op(&mut m, d(46, 30, 4, 0)),
        Err(Fault::MachineCheck(0).into())
    );
    assert_eq!(m.cpu.gpr, registers);
    assert_eq!(
        op(&mut m, d(47, 30, 4, 0)),
        Err(Fault::MachineCheck(0).into())
    );
    assert_eq!(m.ram(0x017f_fffc, 4).unwrap(), &[1, 2, 3, 4]);
}

#[test]
fn floating_transfers_preserve_the_other_lane_or_duplicate_by_pse() {
    let mut m = machine();
    m.cpu.msr = ppc::MSR_FP;
    m.cpu.gpr[5] = 8;
    for pse in [false, true] {
        m.cpu.spr[920] = if pse { ppc::HID2_PSE } else { 0 };
        for (direct, indexed, bits, raw) in [
            (
                48,
                535,
                (-2.5f64).to_bits(),
                &0xc020_0000u32.to_be_bytes()[..],
            ),
            (
                50,
                599,
                0x4009_21fb_5444_2d18,
                &0x4009_21fb_5444_2d18u64.to_be_bytes()[..],
            ),
        ] {
            m.write_physical(0x2008, raw).unwrap();
            for (instruction, update) in forms(direct, indexed) {
                m.cpu.gpr[4] = 0x2000;
                m.cpu.fpr[3] = [0, 0x7ff8_0000_0000_2222];
                op(&mut m, instruction).unwrap();
                let lane1 = if pse && direct == 48 {
                    bits
                } else {
                    0x7ff8_0000_0000_2222
                };
                assert_eq!(m.cpu.fpr[3], [bits, lane1]);
                assert_eq!(m.cpu.gpr[4], if update { 0x2008 } else { 0x2000 });
            }
        }
        for (direct, indexed, value, memory) in [
            (
                52,
                663,
                0x4004_0000_0000_0000,
                &0x4020_0000u32.to_be_bytes()[..],
            ),
            (
                54,
                727,
                0xc009_21fb_5444_2d18,
                &0xc009_21fb_5444_2d18u64.to_be_bytes()[..],
            ),
        ] {
            for (instruction, update) in forms(direct, indexed) {
                m.cpu.gpr[4] = 0x2000;
                m.cpu.fpr[3] = [value, 0x0123_4567_89ab_cdef];
                m.write_physical(0x2008, &[0; 8]).unwrap();
                op(&mut m, instruction).unwrap();
                assert_eq!(m.ram(0x2008, memory.len()).unwrap(), memory);
                assert_eq!(m.cpu.gpr[4], if update { 0x2008 } else { 0x2000 });
            }
        }
    }
    m.cpu.gpr[4] = 0x2000;
    m.cpu.fpr[3][0] = 0xfff8_0000_1234_5678;
    op(&mut m, x(3, 4, 5, 983, false)).unwrap(); // stfiwx
    assert_eq!(m.ram(0x2008, 4).unwrap(), &[0x12, 0x34, 0x56, 0x78]);
    assert_eq!(
        op(&mut m, d(49, 3, 4, 1)),
        Err(Fault::Alignment(0x2001).into())
    );
    assert_eq!(m.cpu.gpr[4], 0x2000);

    let signaling = 0xff80_0011u32.to_be_bytes();
    m.write_physical(0x2008, &signaling).unwrap();
    op(&mut m, d(48, 3, 4, 8)).unwrap(); // lfs does not quiet a signaling NaN
    assert_eq!(m.cpu.fpr[3], [0xfff0_0002_2000_0000; 2]);
    op(&mut m, d(52, 3, 4, 12)).unwrap(); // stfs preserves the stored representation
    assert_eq!(m.ram(0x200c, 4).unwrap(), &signaling);
}

#[test]
fn quantized_transfers_cover_types_signed_scale_lanes_and_update_forms() {
    use std::borrow::Cow;
    for profile in [Profile::GameCube, Profile::Wii] {
        let mut m = Machine::new(Config::new(profile), NullBus);
        m.cpu.msr = ppc::MSR_FP;
        m.write_spr(920, ppc::HID2_PSE).unwrap();
        if profile == Profile::Wii {
            m.write_spr(1011, 0x0108_0000).unwrap();
        }
        type QuantizationCase = (u32, i32, &'static [u8], [f64; 2], [f64; 2], &'static [u8]);
        let cases: [QuantizationCase; 5] = [
            (
                0,
                0,
                &[0x40, 0, 0, 0, 0xc0, 0x40, 0, 0],
                [2., -3.],
                [4.5, -2.25],
                &[0x40, 0x90, 0, 0, 0xc0, 0x10, 0, 0],
            ),
            (4, 1, &[2, 254], [1., 127.], [-3., 130.], &[0, 255]),
            (
                5,
                -1,
                &[0, 2, 255, 254],
                [4., 131_068.],
                [-2., 200_000.],
                &[0, 0, 255, 255],
            ),
            (6, 1, &[252, 8], [-2., 4.], [-70., 65.], &[128, 127]),
            (
                7,
                -1,
                &[128, 0, 0, 12],
                [-65_536., 24.],
                [-80_000., 70_000.],
                &[128, 0, 127, 255],
            ),
        ];
        for (kind, scale, raw, dequantized, input, quantized) in cases {
            let scale = (scale as u32 & 63) << 8;
            m.write_spr(915, (kind | scale) << 16 | (kind | scale))
                .unwrap();
            m.cpu.gpr[5] = 8;
            for (indexed, update) in [(false, false), (false, true), (true, false), (true, true)] {
                for single in [false, true] {
                    let encode = |store| {
                        if indexed {
                            let xo = 6 + u32::from(store) + u32::from(update) * 32;
                            (4 << 26)
                                | (3 << 21)
                                | (4 << 16)
                                | (5 << 11)
                                | (u32::from(single) << 10)
                                | (3 << 7)
                                | (xo << 1)
                        } else {
                            let major = 56 + u32::from(store) * 4 + u32::from(update);
                            d(major, 3, 4, (i32::from(single) << 15) | (3 << 12) | 8)
                        }
                    };
                    m.cpu.gpr[4] = 0x2000;
                    m.write_physical(0x2008, raw).unwrap();
                    op(&mut m, encode(false)).unwrap();
                    let [first, second] = dequantized;
                    let lanes = [first, if single { 1. } else { second }];
                    assert_eq!(m.cpu.fpr[3], lanes.map(f64::to_bits));
                    assert_eq!(m.cpu.gpr[4], if update { 0x2008 } else { 0x2000 });

                    m.cpu.gpr[4] = 0x2000;
                    m.cpu.fpr[3] = input.map(f64::to_bits);
                    m.write_physical(0x2008, &[0xaa; 8]).unwrap();
                    op(&mut m, encode(true)).unwrap();
                    let expected = if single {
                        let mut expected = vec![0xaa; quantized.len()];
                        let width = quantized.len() / 2;
                        expected[..width].copy_from_slice(&quantized[..width]);
                        Cow::Owned(expected)
                    } else {
                        Cow::Borrowed(quantized)
                    };
                    assert_eq!(m.ram(0x2008, expected.len()).unwrap(), expected.as_ref());
                    assert_eq!(m.cpu.gpr[4], if update { 0x2008 } else { 0x2000 });
                }
            }
        }
    }
}

#[test]
fn single_stores_select_bits_without_rounding_or_touching_fpscr() {
    let mut m = machine();
    m.cpu.msr = ppc::MSR_FP;
    m.cpu.gpr[5] = 8;

    for (source, expected) in [
        (0x3ff0_0000_1800_0000, 0x3f80_0000u32), // 1 + 3*2^-25 truncates to 1
        (0x380f_ffff_ffff_ffff, 0x007f_ffff),    // just below the smallest normal
        (0xb6a8_0000_0000_0000, 0x8000_0001),    // -1.5 * 2^-149
        (0x8000_0000_0000_0000, 0x8000_0000),    // -0
        (0x7ff0_0000_0000_0001, 0x7f80_0000),    // discarded NaN payload bits
        (0x36a0_0000_0000_0000, 0x0000_0001),    // 2^-149
        (0x3690_0000_0000_0000, 0x3480_0000),    // 2^-150: project-defined bit selection
    ] {
        for (instruction, update) in forms(52, 663) {
            m.cpu.gpr[4] = 0x2000;
            m.cpu.fpr[3] = [source, 0x0123_4567_89ab_cdef];
            m.cpu.fpscr = 0x8202_4002;
            op(&mut m, instruction).unwrap();
            assert_eq!(
                m.ram(0x2008, 4).unwrap(),
                &expected.to_be_bytes(),
                "{source:016x}"
            );
            assert_eq!(m.cpu.gpr[4], if update { 0x2008 } else { 0x2000 });
            assert_eq!(m.cpu.fpscr, 0x8202_4002);
            assert_eq!(m.cpu.fpr[3], [source, 0x0123_4567_89ab_cdef]);
        }
    }
}

#[test]
fn emitted_quantized_transfers_match_reference_at_ram_edges() {
    let mut emitted = Machine::new(Config::new(Profile::Wii), NullBus);
    let mut reference = Machine::new(Config::new(Profile::Wii), NullBus);
    for m in [&mut emitted, &mut reference] {
        m.cpu.msr = ppc::MSR_FP | ppc::MSR_DR | ppc::MSR_ME;
        m.map_boot_memory();
        m.write_spr(920, ppc::HID2_PSE).unwrap();
        m.refresh_limits(u64::MAX);
        assert_eq!(m.region_mem_mask(), 15);
    }

    for (alias, end) in [
        (0x8000_0000, 0x0180_0000),
        (0xc000_0000, 0x0180_0000),
        (0x8000_0000, 0x1400_0000),
        (0xc000_0000, 0x1400_0000),
    ] {
        for (kind, width) in [(0, 4), (4, 1), (5, 2), (6, 1), (7, 2)] {
            for scale in [0, 31, 32, 63] {
                let control = kind | scale << 8;
                for major in [56, 57, 60, 61] {
                    for single in [false, true] {
                        let word = d(major, 3, 4, (i32::from(single) << 15) | (3 << 12) | 4);
                        let physical = end - width * if single { 1 } else { 2 };
                        for m in [&mut emitted, &mut reference] {
                            m.cpu.gpr[4] = alias + physical - 4;
                            m.cpu.fpr[3] = [0x7ff0_0000_2000_0000, 0xfff8_0000_2000_0000];
                            m.cpu.fpscr = 0x8202_4002;
                            m.write_spr(915, control << 16 | control).unwrap();
                            m.write_physical(end - 8, &[0x7f, 0x81, 0, 1, 0xff, 0x81, 0, 2])
                                .unwrap();
                        }
                        assert!(cpu_hot_path::quantized(&mut emitted, word), "{word:08x}");
                        op(&mut reference, word).unwrap();
                        assert_eq!(emitted.cpu, reference.cpu);
                        assert_eq!(emitted.ram(end - 8, 8), reference.ram(end - 8, 8));
                    }
                }
            }
        }
    }

    // U16 can be unaligned and the two lanes can cross a BAT lookup page.
    for m in [&mut emitted, &mut reference] {
        m.cpu.gpr[4] = 0xd001_fffb;
        m.write_spr(915, 7 << 16 | 7).unwrap();
        m.write_physical(0x1001_ffff, &[0x80, 0x01, 0xff, 0xff])
            .unwrap();
    }
    let word = d(57, 3, 4, (3 << 12) | 4);
    assert!(cpu_hot_path::quantized(&mut emitted, word));
    op(&mut reference, word).unwrap();
    assert_eq!(emitted.cpu, reference.cpu);
    assert_eq!(emitted.cpu.fpr[3], [-32767f64, -1.].map(f64::to_bits));
}

#[test]
fn emitted_quantized_faults_keep_precise_cpu_and_memory_state() {
    let mut emitted = Machine::new(Config::new(Profile::Wii), NullBus);
    let mut reference = Machine::new(Config::new(Profile::Wii), NullBus);
    for (address, msr, hid2, gqr) in [
        (0x8000_2001, ppc::MSR_FP, ppc::HID2_PSE, 0),
        (0x8000_2001, 0, 0, 0),
        (0x8000_2000, ppc::MSR_FP, 0, 0),
        (0x8000_2000, ppc::MSR_FP, ppc::HID2_PSE, 1),
        (0xa000_0000, ppc::MSR_FP, ppc::HID2_PSE, 0),
        (0x817f_fffc, ppc::MSR_FP, ppc::HID2_PSE, 0),
        (0x93ff_fffd, ppc::MSR_FP, ppc::HID2_PSE, 5),
    ] {
        for major in [57, 61] {
            for m in [&mut emitted, &mut reference] {
                m.cpu.pc = 0x1000;
                m.cpu.msr = msr | ppc::MSR_DR | ppc::MSR_ME;
                m.map_boot_memory();
                m.write_spr(920, hid2).unwrap();
                m.write_spr(915, gqr << 16 | gqr).unwrap();
                m.refresh_limits(u64::MAX);
                m.cpu.gpr[4] = address - 4;
                m.cpu.fpr[3] = [1f64.to_bits(), 2f64.to_bits()];
                for physical in [0x2000, 0x017f_fffc, 0x13ff_fffc] {
                    m.write_physical(physical, &[1, 2, 3, 4]).unwrap();
                }
            }
            let word = d(major, 3, 4, (3 << 12) | 4);
            let before = emitted.cpu.clone();
            assert!(!cpu_hot_path::quantized(&mut emitted, word));
            assert_eq!(emitted.cpu, before);
            let exact = |m: &mut Machine| op(m, word);
            assert!(!reference.compiled_instruction(u64::MAX, word, exact));
            assert!(!emitted.compiled_instruction(u64::MAX, word, exact));
            assert_eq!(emitted.cpu, reference.cpu);
            assert_eq!(emitted.last_exception, reference.last_exception);
            assert_eq!(emitted.time, reference.time);
            for physical in [0x2000, 0x017f_fffc, 0x13ff_fffc] {
                assert_eq!(emitted.ram(physical, 4), reference.ram(physical, 4));
                assert_eq!(emitted.ram(physical, 4).unwrap(), &[1, 2, 3, 4]);
            }
        }
    }
}

#[test]
fn emitted_quantized_stores_defer_gathering_and_reservations_to_the_reference() {
    struct Silent;
    impl alchemii_runtime::Host for Silent {}

    let mut emitted = machine();
    let mut reference = machine();
    for m in [&mut emitted, &mut reference] {
        m.attach_gamecube(
            alchemii_runtime::HardwareConfig::default(),
            Vec::new(),
            None,
            Silent,
        );
        m.cpu.msr = ppc::MSR_FP | ppc::MSR_DR;
        m.map_boot_memory();
        m.write_spr(921, 0x8000).unwrap();
        m.write_spr(920, ppc::HID2_PSE | 1 << 30).unwrap();
        m.refresh_limits(u64::MAX);
        assert_eq!(m.region_mem_mask(), 1);
    }

    let psq_stu = d(61, 3, 4, (1 << 15) | (3 << 12) | 4);
    for lane in 0..8u32 {
        for m in [&mut emitted, &mut reference] {
            m.cpu.gpr[4] = 0xc000_7ffc;
            m.cpu.fpr[3][0] = f64::from(lane + 1).to_bits();
        }
        assert!(!cpu_hot_path::quantized(&mut emitted, psq_stu));
        op(&mut emitted, psq_stu).unwrap();
        op(&mut reference, psq_stu).unwrap();
        assert_eq!(emitted.cpu, reference.cpu);
        assert_eq!(emitted.ram(0x8000, 32), reference.ram(0x8000, 32));
        if lane < 7 {
            assert_eq!(emitted.ram(0x8000, 32).unwrap(), &[0; 32]);
        }
    }
    assert_eq!(emitted.ram(0x8000, 4).unwrap(), &1f32.to_be_bytes());
    assert_eq!(emitted.ram(0x801c, 4).unwrap(), &8f32.to_be_bytes());

    for m in [&mut emitted, &mut reference] {
        m.cpu.gpr[4] = 0x8000_8ffc;
        m.reserve(0x8000_9000).unwrap();
    }
    assert!(!cpu_hot_path::quantized(&mut emitted, psq_stu));
    for m in [&mut emitted, &mut reference] {
        op(m, psq_stu).unwrap();
        assert!(
            !m.conditional_store(Store {
                access: Access {
                    address: 0x8000_9000,
                    width: 4
                },
                value: 0,
            })
            .unwrap()
        );
        assert_eq!(m.ram(0x9000, 4).unwrap(), &8f32.to_be_bytes());
    }
    assert_eq!(emitted.cpu, reference.cpu);
}
