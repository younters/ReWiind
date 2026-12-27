mod common;
use common::*;
use alchemii_dsp::Core;

fn parallel(extension: u16) -> Core {
    let mut core = program(&[0x8000 | extension]);
    for n in 0..4 {
        core.set_register(n, 0x20 + n as u16 * 0x10);
        core.set_register(4 + n, 0xFFFE);
        core.set_register(28 + n, 0x1111 * (n as u16 + 1));
        let address = core.register(n) as usize;
        core.data_memory_mut()[address] = 0x0100 * (n as u16 + 1) + n as u16;
    }
    core
}

#[test]
fn dr_ir_nr_and_mv() {
    for n in 0..4 {
        for (extension, expected) in [(4 + n, 0x1F), (8 + n, 0x21), (12 + n, 0x1E)] {
            let mut core = parallel(extension);
            core.set_register(n as u8, 0x20);
            core.step(&mut TestBus::new());
            assert_eq!(core.register(n as u8), expected, "ext={extension:02X}");
        }
    }
    for d in 0..4 {
        for s in 0..4 {
            let mut core = parallel(0x10 | d << 2 | s);
            core.step(&mut TestBus::new());
            assert_eq!(core.register(24 + d as u8), 0x1111 * (s + 1));
        }
    }
}

#[test]
fn store_extensions_s_and_sn() {
    for s in 0..4 {
        for d in 0..4 {
            for n in 0..2 {
                let extension = 0x20 | s << 3 | n << 2 | d;
                let mut core = parallel(extension);
                let address = core.register(d as u8);
                core.step(&mut TestBus::new());
                assert_eq!(core.data_memory()[address as usize], 0x1111 * (s + 1));
                assert_eq!(
                    core.register(d as u8),
                    if n == 0 { address + 1 } else { address - 2 }
                );
            }
        }
    }
}

#[test]
fn load_extensions_l_and_ln_cover_all_destinations() {
    for d in 0..8 {
        for s in 0..4 {
            for n in 0..2 {
                let extension = 0x40 | d << 3 | n << 2 | s;
                let mut core = parallel(extension);
                let address = core.register(s as u8);
                let expected = core.data_memory()[address as usize];
                core.step(&mut TestBus::new());
                assert_eq!(core.register(24 + d as u8), expected, "ext={extension:02X}");
                assert_eq!(
                    core.register(s as u8),
                    if n == 0 { address + 1 } else { address - 2 }
                );
            }
        }
    }
}

#[test]
fn ls_sl_families_have_distinct_data_and_all_post_steps() {
    for operation in 0..8 {
        for d in 0..4 {
            for s in 0..2 {
                let extension = 0x80 | d << 4 | operation << 1 | s;
                let mut core = parallel(extension);
                core.set_register(0, 0x10);
                core.set_register(3, 0x40);
                core.data_memory_mut()[0x10] = 0x1111;
                core.data_memory_mut()[0x40] = 0x4444;
                core.step(&mut TestBus::new());
                let reverse = operation & 1 != 0;
                assert_eq!(
                    core.register(24 + d as u8),
                    if reverse { 0x4444 } else { 0x1111 }
                );
                assert_eq!(
                    core.data_memory()[if reverse { 0x10 } else { 0x40 }],
                    if s == 0 { 0x3333 } else { 0x4444 }
                );
                assert_eq!(
                    core.register(0),
                    if operation & 2 != 0 { 0x0E } else { 0x11 }
                );
                assert_eq!(
                    core.register(3),
                    if operation & 4 != 0 { 0x3E } else { 0x41 }
                );
            }
        }
    }
}

#[test]
fn ld_ldn_ldm_ldnm_cover_all_halves_and_addresses() {
    for form in 0..4 {
        for d in 0..2 {
            for r in 0..2 {
                for s in 0..3 {
                    let extension = 0xC0 | d << 5 | r << 4 | form << 2 | s;
                    let mut core = parallel(extension);
                    core.set_register(s as u8, 0x20 + s);
                    core.set_register(3, 0x40);
                    let address = 0x20 + s;
                    let first = core.data_memory()[address as usize];
                    let second = core.data_memory()[0x40];
                    core.step(&mut TestBus::new());
                    assert_eq!(
                        core.register(24 + 2 * d as u8),
                        first,
                        "ext={extension:02X}"
                    );
                    assert_eq!(
                        core.register(25 + 2 * r as u8),
                        second,
                        "ext={extension:02X}"
                    );
                    assert_eq!(
                        core.register(s as u8),
                        if form & 1 != 0 {
                            address - 2
                        } else {
                            address + 1
                        }
                    );
                    assert_eq!(core.register(3), if form & 2 != 0 { 0x3E } else { 0x41 });
                }
            }
        }
    }
}

#[test]
fn ldax_forms_always_pair_ar0_or_ar1_with_ar3() {
    for form in 0..4 {
        for s in 0..2 {
            for r in 0..2 {
                let extension = 0xC3 | s << 5 | r << 4 | form << 2;
                let mut core = parallel(extension);
                core.set_register(s as u8, 0x20 + s);
                core.set_register(3, 0x40);
                let address = 0x20 + s;
                let high = core.data_memory()[address as usize];
                let low = core.data_memory()[0x40];
                core.step(&mut TestBus::new());
                assert_eq!(core.register(26 + r as u8), high);
                assert_eq!(core.register(24 + r as u8), low);
                assert_eq!(
                    core.register(s as u8),
                    if form & 1 != 0 {
                        address - 2
                    } else {
                        address + 1
                    }
                );
                assert_eq!(core.register(3), if form & 2 != 0 { 0x3E } else { 0x41 });
            }
        }
    }
}

#[test]
fn parallel_saturating_reads_and_sign_extending_loads() {
    for sxm in 0..2 {
        let mut core = parallel(0x12); // 'MV ax0.l, ac0.m
        core.set_accumulator(0, 0x1_1234_0000);
        core.set_status(sxm << 14);
        core.step(&mut TestBus::new());
        assert_eq!(core.register(24), if sxm == 0 { 0x1234 } else { 0x7FFF });

        let mut core = parallel(0x30); // 'S @ar0, ac0.m
        core.set_accumulator(0, -0x1_1234_0000);
        core.set_status(sxm << 14);
        core.step(&mut TestBus::new());
        assert_eq!(
            core.data_memory()[0x20],
            if sxm == 0 {
                (-0x1_1234_i64) as u16
            } else {
                0x8000
            }
        );

        let mut core = parallel(0x70); // 'L ac0.m, @ar0
        core.data_memory_mut()[0x20] = 0x8000;
        core.set_status(sxm << 14);
        core.step(&mut TestBus::new());
        assert_eq!(
            core.accumulator(0),
            if sxm == 0 { 0x8000_1111 } else { -0x8000_0000 }
        );
    }
}

#[test]
fn parallel_reads_old_state_and_or_merges_register_writes() {
    let mut core = program(&[0x6C10]); // MOV ac0, ac1 + 'MV ax0.l, ac0.l
    core.set_accumulator(0, 0x1234);
    core.set_accumulator(1, 0x5678);
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), 0x5678);
    assert_eq!(core.register(24), 0x1234);
    assert_eq!(flags(&core), 0x20);

    let mut core = program(&[0x4C70]); // ADD ac0, ac1 + 'L ac0.m, @ar0
    core.set_accumulator(0, 1);
    core.set_accumulator(1, 2);
    core.set_register(0, 0x20);
    core.data_memory_mut()[0x20] = 5;
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), 0x5_0003);
    assert_eq!(core.register(0), 0x21);
    assert_eq!(flags(&core), 0x20);
}

#[test]
fn parallel_merges_a_write_even_when_its_value_matches_the_input() {
    let mut core = program(&[0x6C70]); // MOV ac0, ac1 + 'L ac0.m, @ar0
    core.set_accumulator(0, 0x0001_0000);
    core.set_accumulator(1, 0x0001_0003);
    core.set_register(0, 0x20);
    core.data_memory_mut()[0x20] = 2;
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), 0x0003_0003);
}
