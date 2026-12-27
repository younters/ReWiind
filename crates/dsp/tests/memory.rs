mod common;
use common::*;
use alchemii_dsp::{Core, Event};

#[test]
fn reset_register_memory_and_coefficient_state() {
    let mut core = Core::new();
    assert_eq!(core, Core::default());
    assert_eq!(core.instruction_memory().len(), 4096);
    assert_eq!(core.data_memory().len(), 4096);
    for index in 0..32 {
        let expected = match index {
            8..=11 => 0xFFFF,
            18 => 0x00FF,
            _ => 0,
        };
        assert_eq!(core.register(index), expected);
    }
    core.set_register(16, 0x0180);
    assert_eq!(core.register(16), 0xFF80);
    core.set_register(22, 0xABCD);
    assert_eq!(core.register(22), 0x00CD);
    core.set_status(0xFFFF);
    assert_eq!(core.status(), 0xFEFF);
    assert!(!core.pending(0));
    assert!(!core.pending(8));

    assert!(!core.load_irom(&[0; 4095]));
    assert!(!core.load_coefficients(&[0; 2047]));
    let coefficients = [0x1234; 2048];
    assert!(core.load_coefficients(&coefficients));
    let mut program = program(&[0x00C0, 0x1001]);
    assert_eq!(program.data_memory()[0], 0);
    let mut bus = TestBus::new();
    program.step(&mut bus);
    assert_eq!(program.register(0), 32767);
}

#[test]
fn start_resets_state_but_keeps_memories_and_loaded_rom() {
    let mut core = program(&[0x0000]);
    core.data_memory_mut()[9] = 0x4567;
    core.instruction_memory_mut()[1] = 0x0021;
    core.set_accumulator(0, 123);
    core.raise(7);
    assert!(core.load_irom(&[0; 4096]));
    core.start(2);
    assert_eq!(core.pc(), 2);
    assert_eq!(core.accumulator(0), 0);
    assert_eq!(core.data_memory()[9], 0x4567);
    assert_eq!(core.instruction_memory()[1], 0x0021);
    assert!(!core.pending(7));
    core.set_pc(0x8000);
    assert_eq!(core.step(&mut TestBus::new()), Event::None);
}

#[test]
fn immediate_and_memory_loads_use_both_sxm_modes() {
    for sxm in [0, 1] {
        let mut core = program(&[0x009E, 0x8001]);
        core.set_accumulator(0, 0x1_0002_0003);
        core.set_status(sxm << 14);
        core.step(&mut TestBus::new());
        let expected = if sxm == 0 {
            0x1_8001_0003
        } else {
            (-0x7FFF_i64) << 16
        };
        assert_eq!(core.accumulator(0), expected);
        assert_eq!(core.register(30), 0x8001);

        let mut core = program(&[0x00DE, 0x0020]);
        core.data_memory_mut()[0x20] = 0x8002;
        core.set_status(sxm << 14);
        core.step(&mut TestBus::new());
        assert_eq!(
            core.accumulator(0),
            if sxm == 0 {
                0x8002_0000
            } else {
                (-0x7FFE_i64) << 16
            }
        );

        let mut core = program(&[0x0E80]);
        core.set_status(sxm << 14);
        core.step(&mut TestBus::new());
        assert_eq!(
            core.accumulator(0),
            if sxm == 0 { 0xFF80_0000 } else { -0x80_0000 }
        );
    }
}

#[test]
fn lrr_and_mrr_loads_sign_extend_or_saturate() {
    for sxm in [0, 1] {
        let mut core = program(&[0x185E]); // LRR ac0.m, @ar2
        core.set_register(2, 0x30);
        core.data_memory_mut()[0x30] = 0x8003;
        core.set_status(sxm << 14);
        core.step(&mut TestBus::new());
        assert_eq!(
            core.accumulator(0),
            if sxm == 0 {
                0x8003_0000
            } else {
                (-0x7FFD_i64) << 16
            }
        );

        let mut core = program(&[0x1FDF]); // MRR ac0.m, ac1.m
        core.set_accumulator(1, 0x1_1234_0000);
        core.set_status(sxm << 14);
        core.step(&mut TestBus::new());
        assert_eq!(core.register(30), if sxm == 0 { 0x1234 } else { 0x7FFF });
        assert_eq!(
            core.accumulator(0),
            if sxm == 0 { 0x1234_0000 } else { 0x7FFF_0000 }
        );

        let mut core = program(&[0x1FDF]);
        core.set_accumulator(1, -0x1_1234_0000);
        core.set_status(sxm << 14);
        core.step(&mut TestBus::new());
        assert_eq!(
            core.register(30),
            if sxm == 0 {
                (-0x1_1234_i64) as u16
            } else {
                0x8000
            }
        );
    }
}

#[test]
fn data_map_bus_coefficients_unmapped_and_read_only_writes() {
    let mut core = program(&[
        0x00C0, 0xFF02, // LR ar0, bus
        0x00E0, 0x1004, // SR bus? source ar0, attempted COEF write
        0x00C1, 0x2000, // LR ar1, unmapped
        0x00E1, 0x0040, // SR ar1 to DRAM
    ]);
    let mut bus = TestBus::new();
    bus.registers[2] = 0xBEEF;
    core.step(&mut bus);
    assert_eq!(core.register(0), 0xBEEF);
    core.step(&mut bus);
    core.step(&mut bus);
    assert_eq!(core.register(1), 0);
    core.step(&mut bus);
    assert_eq!(core.data_memory()[0x40], 0);
    assert_eq!(bus.writes, []);

    let mut core = program(&[0x00E0, 0xFF03]);
    core.set_register(0, 0x1234);
    core.step(&mut bus);
    assert_eq!(bus.registers[3], 0x1234);

    let mut core = program(&[0x16A5, 0x9876]);
    core.step(&mut bus);
    assert_eq!(bus.registers[0xA5], 0x9876);
}

#[test]
fn lrs_srs_and_srsh_use_config_as_high_byte() {
    let mut core = program(&[0x2240, 0x2E20, 0x2901]);
    core.set_register(18, 0);
    core.data_memory_mut()[0x40] = 0x8004;
    core.set_accumulator(0, 0x1_1234_0000);
    core.set_accumulator(1, -0x1_8000_0000);
    core.set_status(0x4000);
    core.step(&mut TestBus::new());
    assert_eq!(core.register(26), 0x8004); // LRS ax0.h, @0x40
    core.step(&mut TestBus::new());
    assert_eq!(core.data_memory()[0x20], 0x7FFF); // SRS @0x20, ac0.m saturates
    core.step(&mut TestBus::new());
    assert_eq!(core.data_memory()[1], 0xFFFE); // SRSH @1, ac1.h
}

#[test]
fn ilrr_forms_read_instruction_space_and_post_step() {
    for form in 0..4 {
        let mut core = program(&[0x0210 | form << 2]);
        core.instruction_memory_mut()[0x40] = 0x8005;
        core.set_register(0, 0x40);
        core.set_register(4, 0xFFFE);
        core.set_status(0x4000);
        core.step(&mut TestBus::new());
        assert_eq!(core.accumulator(0), (-0x7FFB_i64) << 16);
        let expected = [0x40, 0x3F, 0x41, 0x3E][form as usize];
        assert_eq!(core.register(0), expected);
    }

    let mut core = program(&[0x0210]);
    core.set_register(0, 0x8000);
    assert_eq!(core.step(&mut TestBus::new()), Event::None);
    assert_eq!(core.register(30), 0);

    let mut core = program(&[0x0210]);
    let mut rom = [0_u16; 4096];
    rom[0] = 0x4567;
    assert!(core.load_irom(&rom));
    core.set_register(0, 0x8000);
    core.step(&mut TestBus::new());
    assert_eq!(core.register(30), 0x4567);
}

#[test]
fn load_store_post_steps() {
    for (word, expected) in [
        (0x1841, 0x20),
        (0x18C1, 0x1F),
        (0x1941, 0x21),
        (0x19C1, 0x1E),
    ] {
        let mut core = program(&[word]);
        core.set_register(2, 0x20);
        core.set_register(6, 0xFFFE);
        core.data_memory_mut()[0x20] = 0x3456;
        core.step(&mut TestBus::new());
        assert_eq!(core.register(1), 0x3456, "{word:04X}");
        assert_eq!(core.register(2), expected, "{word:04X}");
    }
    for (word, expected) in [
        (0x1A41, 0x20),
        (0x1AC1, 0x1F),
        (0x1B41, 0x21),
        (0x1BC1, 0x1E),
    ] {
        let mut core = program(&[word]);
        core.set_register(2, 0x20);
        core.set_register(6, 0xFFFE);
        core.set_register(1, 0x4567);
        core.step(&mut TestBus::new());
        assert_eq!(core.data_memory()[0x20], 0x4567, "{word:04X}");
        assert_eq!(core.register(2), expected, "{word:04X}");
    }
}

#[test]
fn rings_wrap_at_both_ends_with_all_step_kinds() {
    for wrapping in [0_u16, 1, 2, 3, 4, 7, 8, 0x1F] {
        let base = 0x40;
        for (word, initial, index, expected) in [
            (0x0008, base + wrapping, 0, base),
            (0x0004, base, 0, base + wrapping),
            (0x0010, base + wrapping, 2, base + 1),
            (0x000C, base, 2, base + wrapping - 1),
        ] {
            let mut core = program(&[word]);
            core.set_register(0, initial);
            core.set_register(4, index);
            core.set_register(8, wrapping);
            core.step(&mut TestBus::new());
            assert_eq!(core.register(0), expected, "w={wrapping:04X} op={word:04X}");
        }
    }

    for (word, initial, index, expected) in [
        (0x0008, 0xFFFE, 0, 0xFFFF),
        (0x0004, 0, 0, 0xFFFF),
        (0x0010, 0xFFFE, 2, 0),
        (0x000C, 0, 2, 0xFFFE),
    ] {
        let mut core = program(&[word]);
        core.set_register(0, initial);
        core.set_register(4, index);
        core.step(&mut TestBus::new());
        assert_eq!(core.register(0), expected);
    }
}

#[test]
fn ring_steps_outside_ring_are_plain_unless_they_leave_block() {
    let mut core = program(&[0x0008]);
    core.set_register(0, 0x43);
    core.set_register(8, 2);
    core.step(&mut TestBus::new());
    assert_eq!(core.register(0), 0x41);

    let mut core = program(&[0x0004]);
    core.set_register(0, 0x43);
    core.set_register(8, 2);
    core.step(&mut TestBus::new());
    assert_eq!(core.register(0), 0x42);

    let mut core = program(&[0x0008]);
    core.set_register(0, 0x45);
    core.set_register(8, 4);
    core.step(&mut TestBus::new());
    assert_eq!(core.register(0), 0x46);
}
