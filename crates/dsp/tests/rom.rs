#![cfg_attr(test, allow(clippy::unwrap_used))]

use alchemii_dsp::{Bus, Core, Event, ProgramSwitch, RomRoutine};

const AR0: u8 = 0;
const AR1: u8 = 1;
const AR2: u8 = 2;
const AR3: u8 = 3;
const IX0: u8 = 4;
const IX1: u8 = 5;
const IX2: u8 = 6;
const IX3: u8 = 7;
const WR0: u8 = 8;
const WR1: u8 = 9;
const WR2: u8 = 10;
const WR3: u8 = 11;
const CONFIG: u8 = 18;
const PROD_L: u8 = 20;
const PROD_M1: u8 = 21;
const PROD_H: u8 = 22;
const PROD_M2: u8 = 23;
const AX0_L: u8 = 24;
const AX1_L: u8 = 25;
const AX0_H: u8 = 26;
const AX1_H: u8 = 27;

struct NullBus;

impl Bus for NullBus {
    fn read_register(&mut self, _address: u16) -> u16 {
        panic!("ROM mixing must never read hardware registers");
    }

    fn write_register(&mut self, _address: u16, _value: u16) {
        panic!("ROM mixing must never write hardware registers");
    }
}

fn set_dest_word(core: &mut Core, base: u16, index: usize, hi: u16, lo: u16) {
    let offset = usize::from(base) + index * 2;
    core.data_memory_mut()[offset] = hi;
    core.data_memory_mut()[offset + 1] = lo;
}

fn dest_word(core: &Core, base: u16, index: usize) -> (u16, u16) {
    let offset = usize::from(base) + index * 2;
    (core.data_memory()[offset], core.data_memory()[offset + 1])
}

fn populated_core() -> Core {
    let mut core = Core::new();
    core.set_pc(0x81F9);
    core.set_register(AR0, 0x0100);
    core.set_register(AR1, 0x0040);
    core.set_register(AR2, 0x0200);
    core.set_register(AR3, 0x0280);
    core.set_register(IX0, 0x0140);
    core.set_register(IX1, 0x0300);
    core.set_register(IX2, 0x0456);
    core.set_register(IX3, 0x0789);
    // Deliberately small wrapping registers to confirm mix ignores them.
    core.set_register(WR0, 0x0003);
    core.set_register(WR1, 0x0001);
    core.set_register(WR2, 0x0005);
    core.set_register(WR3, 0x0007);
    core.set_register(CONFIG, 0x5A);
    // Clear SET40 (bit 14), set AM (bit 13), clear SU (bit 15) to confirm modes are ignored.
    core.set_status(0x20FF);
    core.set_register(PROD_L, 0x1111);
    core.set_register(PROD_M1, 0x2222);
    core.set_register(PROD_H, 0x0033);
    core.set_register(PROD_M2, 0x4444);
    core.set_accumulator(0, 0x0012_3456_789A);
    core.set_accumulator(1, -0x0005_4321_0FED);
    core.set_register(AX0_L, 0xAAAA);
    core.set_register(AX0_H, 0xBBBB);
    core.set_register(AX1_L, 0xCCCC);
    core.set_register(AX1_H, 0xDDDD);
    for stack in 12..=15 {
        core.set_register(stack, 0x0500 + u16::from(stack));
    }
    core.instruction_memory_mut()[0] = 0x1234;
    core.instruction_memory_mut()[4095] = 0x5678;
    core
}

#[test]
fn rom_routine_addresses_and_instructions() {
    for address in 0..=u16::MAX {
        let expected = match address {
            0x8000 => Some(RomRoutine::Loader),
            0x80B5 => Some(RomRoutine::SwitchProgram),
            0x81F9 => Some(RomRoutine::MixOne),
            0x80E7 => Some(RomRoutine::MixTwo),
            0x845D => Some(RomRoutine::MixOneRamp),
            0x8282 => Some(RomRoutine::MixTwoRamp),
            _ => None,
        };
        assert_eq!(RomRoutine::at(address), expected, "address {address:#06x}");
    }

    assert_eq!(RomRoutine::Loader.instructions(), 0);
    assert_eq!(RomRoutine::SwitchProgram.instructions(), 0);
    assert_eq!(RomRoutine::MixOne.instructions(), 200);
    assert_eq!(RomRoutine::MixTwo.instructions(), 400);
    assert_eq!(RomRoutine::MixOneRamp.instructions(), 280);
    assert_eq!(RomRoutine::MixTwoRamp.instructions(), 560);
}

#[test]
fn program_switch_reads_distinct_registers() {
    let mut core = Core::new();
    core.set_register(AR0, 0x0123);
    core.set_register(AR1, 0x9999);
    core.set_register(AR2, 0x8888);
    core.set_register(AR3, 0x7777);
    core.set_register(IX0, 0x8012);
    core.set_register(IX1, 0x3456);
    core.set_register(IX2, 0x0040);
    core.set_register(IX3, 0x0800);
    core.set_register(AX0_H, 0x80AB);
    core.set_register(AX0_L, 0xCDEF);
    core.set_register(AX1_H, 0x0100);
    core.set_register(AX1_L, 0x0420);

    assert_eq!(
        core.program_switch(),
        ProgramSwitch {
            instruction_source: 0x8012_3456,
            instruction_destination: 0x0040,
            instruction_bytes: 0x0800,
            data_source: 0x80AB_CDEF,
            data_destination: 0x0100,
            data_bytes: 0x0420,
            start: 0x0123,
        }
    );
}

#[test]
fn mix_non_mixing_routines_are_noop() {
    for routine in [RomRoutine::Loader, RomRoutine::SwitchProgram] {
        let mut core = populated_core();
        let before = core.clone();
        core.mix(routine);
        assert_eq!(core, before);
    }
}

const VECTOR_INDICES: [usize; 5] = [0, 1, 2, 3, 31];

struct MixVector {
    samples: [i16; 5],
    volume: u16,
    step: i16,
    initial_plane: [i32; 5],
    final_plane: [i32; 5],
    final_volume: u16,
    last: i16,
}

fn call_fixture(core: &mut Core, entry: u16) {
    core.instruction_memory_mut()[0x10..0x12].copy_from_slice(&[0x02BF, entry]);
    core.set_pc(0x10);
    assert_eq!(core.step(&mut NullBus), Event::None);
    assert_eq!(core.step(&mut NullBus), Event::Rom { address: entry });
    core.mix(RomRoutine::at(entry).unwrap());
    core.rom_return();
    assert_eq!(core.pc(), 0x12);
}

fn check_mix_vectors(
    entry: u16,
    first: &MixVector,
    second: Option<&MixVector>,
    shared_input: bool,
) {
    let mut core = populated_core();
    let ramped = matches!(entry, 0x845D | 0x8282);
    if ramped {
        let scratch_len = if second.is_some() { 64 } else { 32 };
        core.data_memory_mut()[0x0280..0x0280 + scratch_len].fill(0xA55A);
    } else {
        core.set_register(AR3, 0x0200);
    }
    if shared_input {
        core.set_register(IX0, 0x0100);
    }
    for guard in [
        0x003F, 0x0044, 0x00FF, 0x0120, 0x013F, 0x0160, 0x01FF, 0x0240, 0x027F, 0x02C0, 0x02FF,
        0x0340,
    ] {
        core.data_memory_mut()[guard] = 0xB000 | guard as u16;
    }
    if entry == 0x845D {
        core.data_memory_mut()[0x02A0] = 0xB2A0;
    }

    let channels = [
        (Some(first), 0x0100, 0x0040, 0x0200, AX0_L),
        (
            second,
            if shared_input { 0x0100 } else { 0x0140 },
            0x0042,
            0x0300,
            AX1_H,
        ),
    ];
    for (vector, input, parameters, plane, _) in channels {
        let Some(vector) = vector else { continue };
        core.data_memory_mut()[parameters..parameters + 2]
            .copy_from_slice(&[vector.volume, vector.step as u16]);
        for (slot, index) in VECTOR_INDICES.into_iter().enumerate() {
            core.data_memory_mut()[input + index] = vector.samples[slot] as u16;
            let value = vector.initial_plane[slot];
            set_dest_word(&mut core, plane, index, (value >> 16) as u16, value as u16);
        }
    }

    let mut expected = core.clone();
    expected.instruction_memory_mut()[0x10..0x12].copy_from_slice(&[0x02BF, entry]);
    expected.set_pc(0x12);
    for (vector, _, parameters, plane, writeback) in channels {
        let Some(vector) = vector else { continue };
        expected.data_memory_mut()[parameters] = vector.final_volume;
        expected.set_register(writeback, vector.last as u16);
        for (index, value) in VECTOR_INDICES.into_iter().zip(vector.final_plane) {
            set_dest_word(
                &mut expected,
                plane,
                index,
                (value >> 16) as u16,
                value as u16,
            );
        }
    }

    call_fixture(&mut core, entry);
    assert_eq!(core, expected, "ROM entry {entry:#06x}");
}

#[test]
fn constant_mixer_acceptance_vectors() {
    check_mix_vectors(
        0x81F9,
        &MixVector {
            samples: [8191, -8191, 2, -2, -7],
            volume: 0x8000,
            step: 99,
            initial_plane: [10, -10, i32::MAX - 1, i32::MIN + 1, 0],
            final_plane: [8201, -8201, i32::MAX, i32::MIN, -7],
            final_volume: 0x8000,
            last: -7,
        },
        None,
        false,
    );

    let first = MixVector {
        samples: [1, -1, 3, -3, -1],
        volume: 0x4000,
        step: 99,
        initial_plane: [0, 0, 7, -7, 0],
        final_plane: [0, -1, 8, -9, -1],
        final_volume: 0x4000,
        last: -1,
    };
    let second = MixVector {
        samples: [32767, -32768, 5, -5, 32767],
        volume: 0xFFFF,
        step: -256,
        initial_plane: [10, -10, 8388607, -8388608, 0],
        final_plane: [65543, -65545, 8388616, -8388618, 65533],
        final_volume: 0xFFFF,
        last: 32767,
    };
    check_mix_vectors(0x80E7, &first, Some(&second), false);
    check_mix_vectors(
        0x80E7,
        &first,
        Some(&MixVector {
            volume: 0,
            final_volume: 0,
            final_plane: second.initial_plane,
            last: 0,
            ..second
        }),
        false,
    );
}

#[test]
fn ramped_mixer_acceptance_vectors() {
    let first = MixVector {
        samples: [32767, -32768, 8192, -8192, -32768],
        volume: 0xFFFF,
        step: 2,
        initial_plane: [0; 5],
        final_plane: [65533, -1, 0, -2, -61],
        final_volume: 0x003F,
        last: -61,
    };
    check_mix_vectors(0x845D, &first, None, false);
    check_mix_vectors(
        0x8282,
        &first,
        Some(&MixVector {
            volume: 1,
            step: -2,
            final_plane: [0, -65535, 16383, -16383, -65475],
            final_volume: 0xFFC1,
            last: -32768,
            ..first
        }),
        true,
    );
}

#[test]
fn each_voice_is_quantized_before_accumulation() {
    let mut core = populated_core();
    core.set_register(AR3, 0x0200);
    core.data_memory_mut()[0x0040] = 0x4000;
    core.data_memory_mut()[0x0100..0x0102].copy_from_slice(&[1, 0xFFFF]);

    call_fixture(&mut core, 0x81F9);
    assert_eq!(dest_word(&core, 0x0200, 0), (0, 0));
    assert_eq!(dest_word(&core, 0x0200, 1), (0xFFFF, 0xFFFF));
    call_fixture(&mut core, 0x81F9);
    assert_eq!(dest_word(&core, 0x0200, 0), (0, 0));
    assert_eq!(dest_word(&core, 0x0200, 1), (0xFFFF, 0xFFFE));
}

#[test]
fn two_voice_frame_retains_integer_planes_and_final_contributions() {
    let mut core = populated_core();
    core.set_register(IX0, 0x0100);
    for (entry, samples, params, final_params, last_left, last_right, first_left) in [
        (
            0x8282,
            [8191_i16, -8192, 2047, -2048],
            [0xFFFE, 2, 0x8000, -3_i16 as u16],
            [0x013E, 2, 0x7E20, -3_i16 as u16],
            -20_i16,
            -2019_i16,
            16381,
        ),
        (
            0x80E7,
            [4095, -4096, 1023, -1024],
            [0x4000, 99, 0, -256_i16 as u16],
            [0x4000, 99, 0, -256_i16 as u16],
            -512,
            0,
            18428,
        ),
    ] {
        for block in core.data_memory_mut()[0x0100..0x0120]
            .as_chunks_mut::<4>()
            .0
        {
            *block = samples.map(|sample| sample as u16);
        }
        core.data_memory_mut()[0x0040..0x0044].copy_from_slice(&params);
        for slice in 0..5 {
            let left_plane = 0x0400 + slice * 64;
            core.set_register(AR2, left_plane);
            core.set_register(IX1, 0x0540 + slice * 64);
            core.set_register(AR3, if entry == 0x8282 { 0x0280 } else { left_plane });
            call_fixture(&mut core, entry);
        }
        assert_eq!(&core.data_memory()[0x0040..0x0044], &final_params);
        assert_eq!(core.register(AX0_L), last_left as u16);
        assert_eq!(core.register(AX1_H), last_right as u16);
        assert_eq!(dest_word(&core, 0x0400, 0), (0, first_left));
        assert_eq!(dest_word(&core, 0x0540, 0), (0, 8191));
    }
}

#[test]
fn supplied_irom_ret_preserves_mixer_state() {
    for entry in [0x81F9, 0x80E7, 0x845D, 0x8282] {
        let mut core = populated_core();
        core.data_memory_mut()[0x0040..0x0044].copy_from_slice(&[0xFFFF, 2, 0x8000, 99]);
        core.data_memory_mut()[0x0100..0x0120].fill(8191);
        core.data_memory_mut()[0x0140..0x0160].fill(8191);
        assert!(core.load_irom(&[0x02DF; 4096]));
        core.instruction_memory_mut()[0x10..0x12].copy_from_slice(&[0x02BF, entry]);
        core.set_pc(0x10);
        let mut expected = core.clone();
        expected.set_pc(0x12);

        assert_eq!(core.step(&mut NullBus), Event::None);
        assert_eq!(core.pc(), entry);
        assert_eq!(core.step(&mut NullBus), Event::None);
        assert_eq!(core, expected, "supplied RET at {entry:#06x}");
    }
}

#[test]
fn channel_two_reads_what_channel_one_wrote_on_overlap() {
    // 1. Channel 2's input IS channel 1's destination (ix0 == ar2).
    {
        let mut core = Core::new();
        core.set_register(AR0, 0x0100);
        core.set_register(IX0, 0x0200);
        core.set_register(AR1, 0x0040);
        core.set_register(AR2, 0x0200);
        core.set_register(IX1, 0x0300);
        core.data_memory_mut()[0x0100..0x0120].fill(0x0005);
        core.data_memory_mut()[0x0040] = 0x8000;
        core.data_memory_mut()[0x0042] = 0x8000;

        core.mix(RomRoutine::MixTwo);

        // Ch1 writes (0x0000, 0x0005) to every pair at 0x0200..0x0240.
        // Ch2 reads 32 words from 0x0200..0x0220: even indices are zero, odd indices are 5.
        for i in 0..32 {
            assert_eq!(dest_word(&core, 0x0200, i), (0x0000, 0x0005));
            let expected_lo = if i % 2 == 0 { 0 } else { 5 };
            assert_eq!(dest_word(&core, 0x0300, i), (0, expected_lo));
        }
        assert_eq!(core.register(AX0_L), 0x0005);
        assert_eq!(core.register(AX1_H), 0x0005);
    }

    // 2. Channel 2's destination IS channel 1's destination (ix1 == ar2):
    // Ch1 saturates to (0x7FFF, 0xFFFF) first, then ch2 subtracts 0x1000.
    {
        let mut core = Core::new();
        core.set_register(AR0, 0x0100);
        core.set_register(IX0, 0x0140);
        core.set_register(AR1, 0x0040);
        core.set_register(AR2, 0x0200);
        core.set_register(IX1, 0x0200);
        core.data_memory_mut()[0x0100] = 0x2000;
        core.data_memory_mut()[0x0140] = 0xF000; // -0x1000
        set_dest_word(&mut core, 0x0200, 0, 0x7FFF, 0xEFFF);
        core.data_memory_mut()[0x0040] = 0x8000;
        core.data_memory_mut()[0x0042] = 0x8000;

        core.mix(RomRoutine::MixTwo);

        assert_eq!(dest_word(&core, 0x0200, 0), (0x7FFF, 0xEFFF));
    }
}

#[test]
fn parameter_block_inside_destination_reads_all_params_first() {
    let mut core = Core::new();
    core.set_register(AR0, 0x0100);
    core.set_register(IX0, 0x0140);
    core.set_register(AR1, 0x0200);
    core.set_register(AR2, 0x0200); // Overlaps parameter block at 0x0200..=0x0203
    core.set_register(IX1, 0x0300);

    core.data_memory_mut()[0x0100..0x0120].fill(0x0010); // +16
    core.data_memory_mut()[0x0101] = 0x0040; // +64
    core.data_memory_mut()[0x0140..0x0160].fill(0x0008); // +8

    core.data_memory_mut()[0x0200] = 0x1000; // vol1
    core.data_memory_mut()[0x0201] = 0x0010; // step1
    core.data_memory_mut()[0x0202] = 0x2000; // vol2
    core.data_memory_mut()[0x0203] = 0xFFF8; // step2 = -8

    core.mix(RomRoutine::MixTwoRamp);

    // Ch1 adds eight at slot 1, changing both words of channel 2's parameters.
    assert_eq!(dest_word(&core, 0x0200, 0), (0x1200, 0x0012));
    assert_eq!(dest_word(&core, 0x0200, 1), (0x1F00, 0x0000));
    assert_eq!(dest_word(&core, 0x0200, 31), (0, 2));
    assert_eq!(core.register(AX0_L), 2);

    // Ch2 uses its original volume and step, before ch1 changed the overlapping plane.
    assert_eq!(dest_word(&core, 0x0300, 0), (0, 2));
    assert_eq!(dest_word(&core, 0x0300, 1), (0, 1));
    assert_eq!(dest_word(&core, 0x0300, 31), (0, 1));
    assert_eq!(core.register(AX1_H), 1);
}

#[test]
fn buffers_at_memory_boundaries_and_hardware_page() {
    // 1. Input crosses 0x0FFF -> 0x1000 (dmem -> coef) and destination crosses 0x0FFF -> 0x1000.
    {
        let mut core = Core::new();
        let mut coef = vec![0_u16; 2048];
        coef[0] = 0x0022;
        coef[1] = 0x0033;
        coef[2047] = 0x0044;
        assert!(core.load_coefficients(&coef));

        core.data_memory_mut()[0x0FFE] = 0x0010;
        core.data_memory_mut()[0x0FFF] = 0x0011;
        core.data_memory_mut()[0x0040] = 0x8000;

        // Input at 0x0FFE reads dmem[0x0FFE]=0x0010, dmem[0x0FFF]=0x0011, coef[0]=0x0022, coef[1]=0x0033, then 0s.
        core.set_register(AR0, 0x0FFE);
        core.set_register(AR1, 0x0040);
        core.set_register(AR2, 0x0200);
        core.mix(RomRoutine::MixOne);

        assert_eq!(dest_word(&core, 0x0200, 0), (0, 0x0010));
        assert_eq!(dest_word(&core, 0x0200, 1), (0, 0x0011));
        assert_eq!(dest_word(&core, 0x0200, 2), (0, 0x0022));
        assert_eq!(dest_word(&core, 0x0200, 3), (0, 0x0033));
        assert_eq!(dest_word(&core, 0x0200, 4), (0x0000, 0x0000));

        // Input at 0x17FF reads coef[2047]=0x0044, then 0x1800.. reads 0.
        core.data_memory_mut()[0x0200..0x0240].fill(0);
        core.set_register(AR0, 0x17FF);
        core.mix(RomRoutine::MixOne);
        assert_eq!(dest_word(&core, 0x0200, 0), (0, 0x0044));
        assert_eq!(dest_word(&core, 0x0200, 1), (0x0000, 0x0000));

        // Destination straddling 0x0FFF and 0x1000:
        // sample 0 reads hi = dmem[0x0FFF] (0x0011), lo = coef[0] (0x0022),
        // subtracts 35 at unity and borrows, so the high word becomes 0x0010.
        // writes to 0x1000.. are ignored and coef stays unchanged.
        core.data_memory_mut()[0x0100..0x0120].fill(-35_i16 as u16);
        core.set_register(AR0, 0x0100);
        core.set_register(AR2, 0x0FFF);
        let mut expected = core.clone();
        expected.data_memory_mut()[0x0FFF] = 0x0010;
        expected.set_register(AX0_L, -35_i16 as u16);
        core.mix(RomRoutine::MixOne);
        assert_eq!(core, expected);
    }

    // 2. Input, destination, and parameter block wrapping across 0xFFFF -> 0x0000 (hardware register page gives 0).
    {
        let mut core = Core::new();
        // Put recognizable data at dmem[0..=5].
        core.data_memory_mut()[0x0000] = 0x1000; // step1 when ar1 = 0xFFFF
        core.data_memory_mut()[0x0001] = 0x8000; // vol2 when ar1 = 0xFFFF
        core.data_memory_mut()[0x0002] = 0x0020; // step2 when ar1 = 0xFFFF
        core.data_memory_mut()[0x0003] = 0x0007;

        // Ch1's input, volume block and output straddle the hardware page.
        // Its first two inputs read as zero. At index 2 it reads 0x1000 from
        // DMEM[0], then writes a contribution of 0x0400 into plane low word DMEM[4].
        // The first volume writeback is ignored at 0xFFFF. The second wraps to DMEM[1].
        core.set_register(AR0, 0xFFFE);
        core.set_register(IX0, 0xFFFD);
        core.set_register(AR1, 0xFFFF);
        core.set_register(AR2, 0xFFFF);
        core.set_register(IX1, 0x0300);

        core.mix(RomRoutine::MixTwoRamp);

        assert_eq!(core.data_memory()[0x0000], 0x1000);
        assert_eq!(core.data_memory()[0x0001], 0x8400);
        assert_eq!(core.data_memory()[0x0002], 0x0020);
        assert_eq!(core.data_memory()[0x0003], 0x0007);
        assert_eq!(core.data_memory()[0x0004], 0x0400);
        // Ch2 sample 0..2 were from 0xFFFD..=0xFFFF -> 0.
        assert_eq!(dest_word(&core, 0x0300, 0), (0x0000, 0x0000));
        assert_eq!(dest_word(&core, 0x0300, 1), (0x0000, 0x0000));
        assert_eq!(dest_word(&core, 0x0300, 2), (0x0000, 0x0000));
        // Ch2 sample 3 reads 0x1000 from DMEM[0] with a volume of 0x8060.
        assert_eq!(dest_word(&core, 0x0300, 3), (0, 0x100C));
        // Ch2 sample 6 reads dmem[3]=0x0007 with vol = 0x8000 + 6*0x0020 = 0x80C0:
        //   Its contribution floors to 7.
        assert_eq!(dest_word(&core, 0x0300, 6), (0, 7));
    }
}

#[test]
fn rom_return_empty_and_filled_call_stack() {
    // Empty call stack: pc becomes 0, nothing else changes.
    {
        let mut core = Core::new();
        core.set_pc(0x81F9);
        let mut expected = core.clone();
        expected.set_pc(0);

        core.rom_return();
        assert_eq!(core.pc(), 0);
        assert!(core.call_stack().is_empty());
        assert_eq!(core, expected);
    }

    // Filled call stack via real CALL instructions, including a call to a ROM address.
    {
        let mut core = Core::new();
        let mut bus = NullBus;
        // 0x0000: CALL 0x0010 (2 words -> pushes 0x0002)
        core.instruction_memory_mut()[0x0000] = 0x02BF;
        core.instruction_memory_mut()[0x0001] = 0x0010;
        // 0x0010: CALL 0x81F9 (2 words -> pushes 0x0012)
        core.instruction_memory_mut()[0x0010] = 0x02BF;
        core.instruction_memory_mut()[0x0011] = 0x81F9;

        assert_eq!(core.step(&mut bus), Event::None);
        assert_eq!(core.pc(), 0x0010);
        assert_eq!(core.step(&mut bus), Event::None);
        assert_eq!(core.pc(), 0x81F9);
        assert_eq!(core.step(&mut bus), Event::Rom { address: 0x81F9 });
        assert_eq!(core.call_stack(), vec![0x0012, 0x0002]);
        assert_eq!(core.caller(), Some(0x0010));

        core.rom_return();
        assert_eq!(core.pc(), 0x0012);
        assert_eq!(core.call_stack(), vec![0x0002]);
        assert_eq!(core.caller(), Some(0x0000));

        core.rom_return();
        assert_eq!(core.pc(), 0x0002);
        assert!(core.call_stack().is_empty());
        assert_eq!(core.caller(), None);

        // One more return on now-empty stack sets pc to 0 without panicking.
        core.rom_return();
        assert_eq!(core.pc(), 0x0000);
        assert!(core.call_stack().is_empty());
    }
}
