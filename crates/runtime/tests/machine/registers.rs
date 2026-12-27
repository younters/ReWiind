use super::*;

#[test]
fn special_register_reset_access_and_reserved_bits() {
    for profile in [Profile::GameCube, Profile::Wii] {
        let mut m = Machine::new(Config::new(profile), NullBus);
        // IBM 750CL Tables 1-2, 1-3, 2-55, 2-56 and 4-9, and the bit diagrams
        // in §2.1.2. Write masks here describe readable data after an all-ones write.
        let mut table = vec![
            (1, 0, 0xe000_007f, true),
            (8, 0, u32::MAX, true),
            (9, 0, u32::MAX, true),
            (18, 0, u32::MAX, false),
            (19, 0, u32::MAX, false),
            (22, u32::MAX, u32::MAX, false),
            (25, 0, 0xffff_01ff, false),
            (26, 0, u32::MAX, false),
            (27, 0, u32::MAX, false),
            (282, 0, 0x8000_003f, false),
            (920, 0, 0x70ff_0000, false),
            (921, 0, 0xffff_ffe0, false),
            (922, 0, u32::MAX, false),
            (923, 0, 0xffff_fffc, false), // With LCE clear, trigger and flush read as zero.
            (952, 0, u32::MAX, false),
            (953, 0, u32::MAX, false),
            (954, 0, u32::MAX, false),
            (955, 0, u32::MAX, false),
            (956, 0, 0xffc0_0000, false),
            (957, 0, u32::MAX, false),
            (958, 0, u32::MAX, false),
            (1008, 0, 0xcbf1_f3ed, false), // Invalidation strobes are self-clearing.
            (1009, 0, 0, false),           // Table 2-6: PLL pins are read-only.
            (1010, 0, u32::MAX, false),
            (1013, 0, u32::MAX, false),
            (1017, 0, 0xc06c_0000, false),
            (1019, 0, 0x1ff, false),
            (1020, 0, 0x3f80_0007, false),
            (1021, 0, 0x3f80_0007, false),
            (1022, 0, 0x3fff, false),
        ];
        table.extend((272..=275).map(|spr| (spr, 0, u32::MAX, false)));
        table.extend((912..=919).map(|spr| (spr, 0, 0x3f07_3f07, false)));
        table.extend((528..=543).map(bat_row));
        if profile == Profile::Wii {
            table.extend((560..=575).map(bat_row));
            table.push((1011, 0x8000_0000, 0xff78_0000, false));
        } else {
            for spr in (560..=575).chain([1011, 1012, 1018]) {
                assert_eq!(op(&mut m, mfspr(3, spr)), Err(ppc::ILLEGAL.into()));
                assert_eq!(op(&mut m, mtspr(4, spr)), Err(ppc::ILLEGAL.into()));
            }
        }

        // Check resets before touching registers that control the interpretation of others.
        for &(spr, reset, _, _) in &table {
            op(&mut m, mfspr(3, spr)).unwrap();
            assert_eq!(m.cpu.gpr[3], reset, "{profile:?} SPR {spr} reset");
        }
        for (spr, reset, ones, user) in table {
            m.cpu.gpr[4] = u32::MAX;
            op(&mut m, mtspr(4, spr)).unwrap();
            op(&mut m, mfspr(3, spr)).unwrap();
            assert_eq!(m.cpu.gpr[3], ones, "{profile:?} SPR {spr} writable bits");
            m.cpu.msr = ppc::MSR_PR;
            m.cpu.gpr[4] = 0;
            if user {
                op(&mut m, mfspr(3, spr)).unwrap();
                assert_eq!(m.cpu.gpr[3], ones);
                op(&mut m, mtspr(4, spr)).unwrap();
                op(&mut m, mfspr(3, spr)).unwrap();
                assert_eq!(m.cpu.gpr[3], 0);
            } else {
                assert_eq!(op(&mut m, mfspr(3, spr)), Err(ppc::PRIVILEGED.into()));
                assert_eq!(op(&mut m, mtspr(4, spr)), Err(ppc::PRIVILEGED.into()));
            }
            m.cpu.msr = 0;
            m.cpu.gpr[4] = reset;
            op(&mut m, mtspr(4, spr)).unwrap();
        }

        let pvr = if profile == Profile::GameCube {
            0x0008_3214
        } else {
            0x0008_7102
        };
        op(&mut m, mfspr(3, 287)).unwrap();
        assert_eq!(m.cpu.gpr[3], pvr);
        assert_eq!(op(&mut m, mtspr(4, 287)), Err(ppc::ILLEGAL.into()));
        m.cpu.msr = ppc::MSR_PR;
        assert_eq!(op(&mut m, mfspr(3, 287)), Err(ppc::PRIVILEGED.into()));
        m.cpu.msr = 0;
        if profile == Profile::Wii {
            for spr in [1012, 1018] {
                op(&mut m, mfspr(3, spr)).unwrap();
                assert_eq!(m.cpu.gpr[3], 0); // Fixed value for unmodelled diode calibration fuses.
                assert_eq!(op(&mut m, mtspr(4, spr)), Err(ppc::ILLEGAL.into()));
                m.cpu.msr = ppc::MSR_PR;
                assert_eq!(op(&mut m, mfspr(3, spr)), Err(ppc::PRIVILEGED.into()));
                m.cpu.msr = 0;
            }
        }
    }
    let mut configured = Machine::new(
        Config {
            pvr: 0xdead_beef,
            ..Config::new(Profile::Wii)
        },
        NullBus,
    );
    op(&mut configured, mfspr(3, 287)).unwrap();
    assert_eq!(configured.cpu.gpr[3], 0xdead_beef);
}

fn bat_row(spr: u32) -> (u32, u32, u32, bool) {
    (
        spr,
        0,
        if spr.is_multiple_of(2) {
            0xfffe_1fff
        } else {
            0xfffe_007b
        },
        false,
    )
}

#[test]
fn timebase_aliases_segment_registers_and_msr() {
    let mut m = machine();
    for (read, write, value) in [(268, 284, 0x1234_5678), (269, 285, 0x9abc_def0)] {
        let mftb = x(3, read & 31, read >> 5, 371, false);
        op(&mut m, mftb).unwrap();
        assert_eq!(m.cpu.gpr[3], 0);
        m.cpu.gpr[4] = value;
        assert_eq!(op(&mut m, mfspr(3, write)), Err(ppc::ILLEGAL.into()));
        assert_eq!(op(&mut m, mtspr(4, read)), Err(ppc::ILLEGAL.into()));
        op(&mut m, mtspr(4, write)).unwrap();
        m.cpu.msr = ppc::MSR_PR;
        op(&mut m, mftb).unwrap();
        assert_eq!(m.cpu.gpr[3], value);
        op(&mut m, mfspr(3, read)).unwrap();
        assert_eq!(m.cpu.gpr[3], value);
        assert_eq!(op(&mut m, mtspr(4, write)), Err(ppc::PRIVILEGED.into()));
        m.cpu.msr = 0;
    }
    assert_eq!(op(&mut m, x(3, 0, 0, 371, false)), Err(ppc::ILLEGAL.into()));

    for (user, supervisor, expected) in [
        (936, 952, u32::MAX),
        (937, 953, u32::MAX),
        (938, 954, u32::MAX),
        (939, 955, u32::MAX),
        (940, 956, 0xffc0_0000),
        (941, 957, u32::MAX),
        (942, 958, u32::MAX),
        (943, 959, 0),
    ] {
        op(&mut m, mfspr(3, user)).unwrap();
        assert_eq!(m.cpu.gpr[3], 0);
        m.cpu.gpr[4] = u32::MAX;
        op(&mut m, mtspr(4, supervisor)).unwrap();
        m.cpu.msr = ppc::MSR_PR;
        op(&mut m, mfspr(3, user)).unwrap();
        assert_eq!(m.cpu.gpr[3], expected);
        assert_eq!(op(&mut m, mtspr(4, user)), Err(ppc::PRIVILEGED.into()));
        m.cpu.msr = 0;
    }
    assert_eq!(op(&mut m, mfspr(3, 1023)), Err(ppc::ILLEGAL.into()));

    for segment in 0..16 {
        let write = x(4, segment, 0, 210, false);
        let read = x(3, segment, 0, 595, false);
        let write_indirect = x(4, 0, 5, 242, false);
        let read_indirect = x(3, 0, 5, 659, false);
        op(&mut m, read).unwrap();
        assert_eq!(m.cpu.gpr[3], 0);
        m.cpu.gpr[4] = u32::MAX;
        m.cpu.gpr[5] = segment << 28 | 0x654_3210;
        op(&mut m, write).unwrap();
        op(&mut m, read_indirect).unwrap();
        assert_eq!(m.cpu.gpr[3], 0xf0ff_ffff);
        m.cpu.gpr[4] = 0x1234_5678;
        op(&mut m, write_indirect).unwrap();
        op(&mut m, read).unwrap();
        assert_eq!(m.cpu.gpr[3], 0x1034_5678);
        m.cpu.msr = ppc::MSR_PR;
        for instruction in [write, read, write_indirect, read_indirect] {
            assert_eq!(op(&mut m, instruction), Err(ppc::PRIVILEGED.into()));
        }
        m.cpu.msr = 0;
    }

    let mfmsr = x(3, 0, 0, 83, false);
    let mtmsr = x(4, 0, 0, 146, false);
    m.cpu.gpr[4] = u32::MAX;
    op(&mut m, mtmsr).unwrap();
    assert_eq!(m.cpu.msr, 0x87c5_ff7f);
    assert_eq!(op(&mut m, mtmsr), Err(ppc::PRIVILEGED.into()));
    assert_eq!(op(&mut m, mfmsr), Err(ppc::PRIVILEGED.into()));
    m.cpu.msr &= !ppc::MSR_PR;
    op(&mut m, mfmsr).unwrap();
    assert_eq!(m.cpu.gpr[3], 0x87c5_bf7f);
}

#[test]
fn cache_ordering_tlb_and_rfi_privilege_and_effects() {
    let mut m = machine();
    m.cpu.gpr[4] = 0x2017;
    m.write_physical(0x1fff, &[0xaa; 34]).unwrap();
    op(&mut m, x(0, 0, 4, 1014, false)).unwrap(); // dcbz, including with DCE clear
    assert_eq!(m.ram(0x2000, 32).unwrap(), &[0; 32]);
    assert_eq!(m.ram(0x1fff, 1).unwrap(), &[0xaa]);
    assert_eq!(m.ram(0x2020, 1).unwrap(), &[0xaa]);

    let dcbz_l = 0x1000_07ec | 4 << 11;
    m.cpu.gpr[4] = 0xe000_0023;
    assert_eq!(op(&mut m, dcbz_l), Err(ppc::ILLEGAL.into()));
    m.write_spr(920, ppc::HID2_LCE).unwrap();
    m.store(Store {
        access: Access {
            address: 0xe000_0020,
            width: 4,
        },
        value: 0xaabb_ccdd,
    })
    .unwrap();
    m.store(Store {
        access: Access {
            address: 0xe000_001c,
            width: 4,
        },
        value: 0x1122_3344,
    })
    .unwrap();
    op(&mut m, dcbz_l).unwrap();
    for address in (0xe000_0020..0xe000_0040).step_by(4) {
        assert_eq!(m.load(Access { address, width: 4 }).unwrap(), 0);
    }
    assert_eq!(
        m.load(Access {
            address: 0xe000_001c,
            width: 4
        })
        .unwrap(),
        0x1122_3344
    );

    m.map_boot_memory();
    m.cpu.msr = ppc::MSR_DR;
    m.cpu.gpr[4] = 0x4000_1234;
    for xo in [54, 86, 470, 278, 246] {
        op(&mut m, x(0, 0, 4, xo, false)).unwrap();
    }
    assert_eq!(
        op(&mut m, x(0, 0, 4, 982, false)), // icbi still needs a translation
        Err(Fault::Storage {
            address: 0x4000_1234,
            cause: 0x4000_0000,
            instruction: false,
        }
        .into())
    );
    // A mapped but read-only region still denies a privileged data invalidate.
    m.write_spr(537, 1).unwrap();
    m.cpu.gpr[4] = 0x8000_1234;
    assert_eq!(
        op(&mut m, x(0, 0, 4, 470, false)),
        Err(Fault::Storage {
            address: 0x8000_1234,
            cause: 0x0a00_0000,
            instruction: false,
        }
        .into())
    );
    m.map_boot_memory();
    m.cpu.gpr[4] = 0xc000_2000;
    assert_eq!(
        op(&mut m, x(0, 0, 4, 1014, false)),
        Err(Fault::Alignment(0xc000_2000).into())
    );

    let rfi = 0x4c00_0064;
    m.cpu.gpr[4] = 0x8000_1234;
    for word in [
        x(0, 0, 4, 470, false),
        x(0, 0, 4, 306, false),
        x(0, 0, 0, 566, false),
    ] {
        op(&mut m, word).unwrap(); // dcbi, tlbie, tlbsync
        m.cpu.msr |= ppc::MSR_PR;
        assert_eq!(op(&mut m, word), Err(ppc::PRIVILEGED.into()));
        m.cpu.msr &= !ppc::MSR_PR;
    }
    m.cpu.msr |= ppc::MSR_PR;
    assert_eq!(op(&mut m, rfi), Err(ppc::PRIVILEGED.into()));
    for word in [0x7c00_04ac, 0x4c00_012c, 0x7c00_06ac] {
        // sync, isync, eieio
        let pc = m.cpu.pc;
        let mut before = m.cpu.clone();
        op(&mut m, word).unwrap();
        before.pc = pc + 4;
        assert_eq!(m.cpu, before);
    }

    // rfi restores the manual's listed bits, clears POW and aligns the PC.
    m.cpu.msr = 0x0005_0008; // POW, ILE and PM
    m.cpu.spr[26] = 0x1003;
    m.cpu.spr[27] = u32::MAX;
    op(&mut m, rfi).unwrap();
    assert_eq!(m.cpu.pc, 0x1000);
    assert_eq!(m.cpu.msr, 0x87c1_ff7b);

    for (xo, mnemonic) in [(310, "eciwx"), (438, "ecowx")] {
        assert_eq!(
            ppc::lower(x(3, 4, 5, xo, false)),
            ppc::Op::Unsupported(mnemonic.into())
        );
    }
}

#[test]
fn runtime_refuses_an_incompatible_generated_table() {
    static OLD: RuntimeTable = RuntimeTable {
        version: alchemii_runtime::INTERFACE_VERSION - 1,
        regions: &[],
    };
    let error = machine().install(&OLD).unwrap_err();
    assert!(error.contains("runtime interface version"));
    assert!(error.contains("does not match generated version"));
}

#[test]
fn profile_defaults_and_configured_clock_advance_time_base() {
    let mut machine_code = vec![d(14, 3, 3, 1); 24];
    machine_code.push(0);
    for (profile, core, bus) in [
        (Profile::GameCube, 486_000_000, 162_000_000),
        (Profile::Wii, 729_000_000, 243_000_000),
    ] {
        let mut config = Config::new(profile);
        assert_eq!((config.core_hz, config.bus_hz), (core, bus));
        config.cycles_per_instruction = 2;
        let mut m = Machine::new(config, NullBus);
        // Twelve core cycles per TB tick on both profiles. Run 6 instructions per tick.
        words(&mut m, 0x1000, &machine_code);
        m.cpu.pc = 0x1000;
        for ticks in 1..=4 {
            assert_eq!(m.run(12), Stop::Budget);
            assert_eq!(m.read_spr(268).unwrap(), ticks);
            assert_eq!(m.read_spr(22).unwrap(), u32::MAX - ticks);
            assert_eq!(m.cpu.gpr[3], ticks * 6);
        }
    }
}

#[test]
fn compatibility_spr_aliases_and_read_only_write_faults_in_both_profiles() {
    for profile in [Profile::GameCube, Profile::Wii] {
        let mut m = Machine::new(Config::new(profile), NullBus);
        m.cpu.gpr[4] = u32::MAX;
        // IBM 750CL §2.1.2.6, compatibility writes to SDA and USDA are ignored.
        for spr in [943, 959] {
            op(&mut m, mtspr(4, spr)).unwrap();
            op(&mut m, mfspr(3, spr)).unwrap();
            assert_eq!(m.cpu.gpr[3], 0);
        }
        for spr in [268, 269, 287, 936, 937, 938, 939, 940, 941, 942] {
            assert_eq!(op(&mut m, mtspr(4, spr)), Err(ppc::ILLEGAL.into()));
            m.cpu.msr = ppc::MSR_PR;
            assert_eq!(op(&mut m, mtspr(4, spr)), Err(ppc::PRIVILEGED.into()));
            m.cpu.msr = 0;
        }
        for spr in [284, 285, 959] {
            m.cpu.msr = ppc::MSR_PR;
            assert_eq!(op(&mut m, mfspr(3, spr)), Err(ppc::PRIVILEGED.into()));
            assert_eq!(op(&mut m, mtspr(4, spr)), Err(ppc::PRIVILEGED.into()));
            m.cpu.msr = 0;
        }
        for spr in [1012, 1018] {
            m.cpu.msr = ppc::MSR_PR;
            let expected = if profile == Profile::Wii {
                ppc::PRIVILEGED
            } else {
                ppc::ILLEGAL
            };
            assert_eq!(op(&mut m, mtspr(4, spr)), Err(expected.into()));
            m.cpu.msr = 0;
        }
        // The 750CL takes an illegal-instruction exception for the optional tlbia.
        assert_eq!(op(&mut m, x(0, 0, 0, 370, false)), Err(ppc::ILLEGAL.into()));
    }
}
