#![cfg_attr(test, allow(clippy::unwrap_used))]

use alchemii_runtime::{
    Config, Controller, ExternalSignals, Frame, HardwareConfig, Host, Machine, NullBus, Profile,
    ReadRequest, Stop, Switches,
    hw::{AI, DI, DSP, EXI, MI, PI, SI, VI},
    ppc::{Access, MSR_DR, MSR_EE, MSR_PR, State, Store},
};
use std::{cell::RefCell, rc::Rc};

#[derive(Default)]
struct Observations {
    frames: Vec<Frame>,
    polls: Vec<(usize, u64, u64)>,
    lines: Vec<String>,
    rumble: Vec<(usize, u8)>,
    switches: Switches,
    external: ExternalSignals,
}

#[derive(Clone, Default)]
struct TestHost(Rc<RefCell<Observations>>);

impl Host for TestHost {
    fn present(&mut self, frame: Frame) {
        self.0.borrow_mut().frames.push(frame);
    }
    fn controller(&mut self, port: usize, frame: u64, time: u64) -> Option<Controller> {
        self.0.borrow_mut().polls.push((port, frame, time));
        (port == 0).then_some(Controller {
            buttons: 0x924,
            stick: [0x18, 0x83],
            c_stick: [0x4b, 0x95],
            triggers: [0xa6, 0x3a],
            analog_buttons: [0xed, 0x7d],
        })
    }
    fn external_signals(&mut self) -> ExternalSignals {
        self.0.borrow().external
    }
    fn switches(&mut self) -> Switches {
        self.0.borrow().switches
    }
    fn log(&mut self, line: &str) {
        self.0.borrow_mut().lines.push(line.into());
    }
    fn rumble(&mut self, port: usize, mode: u8) {
        self.0.borrow_mut().rumble.push((port, mode));
    }
}

fn machine(hz: u32, cost: u32, config: HardwareConfig, host: TestHost) -> Machine {
    let mut m = Machine::new(
        Config {
            core_hz: hz,
            cycles_per_instruction: cost,
            ..Config::new(Profile::GameCube)
        },
        NullBus,
    );
    m.attach_gamecube(config, vec![0x17; 32], Some(0x1000), host);
    m.write_physical(0x4000, &0x4800_0000u32.to_be_bytes())
        .unwrap(); // b .
    m.cpu.pc = 0x4000;
    m
}

fn read(m: &mut Machine, address: u32, width: u8) -> u32 {
    m.load(Access { address, width }).unwrap() as u32
}

fn write(m: &mut Machine, address: u32, width: u8, value: u32) {
    m.store(Store {
        access: Access { address, width },
        value: value.into(),
    })
    .unwrap();
}

fn get(m: &mut Machine, address: u32) -> u32 {
    read(m, address, 4)
}

fn set(m: &mut Machine, address: u32, value: u32) {
    write(m, address, 4, value);
}

fn at(m: &mut Machine, time: u64) {
    assert_eq!(m.run(time - m.time), Stop::Budget);
    assert_eq!(m.time, time);
}

#[test]
fn processor_memory_and_dsp_registers_and_bus_diagnostics() {
    let host = TestHost::default();
    let mut m = machine(1_000_000, 1, HardwareConfig::default(), host.clone());
    assert_eq!(get(&mut m, PI), 1 << 16);
    assert_eq!(get(&mut m, PI + 0x2c), 0x2000_0000);
    set(&mut m, PI + 0x2c, 0);
    assert_eq!(get(&mut m, PI + 0x2c), 0x2000_0000);
    set(&mut m, PI + 4, u32::MAX);
    assert_eq!(get(&mut m, PI + 4), 0x3fff);
    set(&mut m, PI + 0x0c, 0x0123_4567);
    write(&mut m, PI + 0x0d, 1, 0x89);
    assert_eq!(get(&mut m, PI + 0x0c), 0x0189_4560);
    host.0.borrow_mut().switches.reset_pressed = true;
    at(&mut m, 1);
    for _ in 0..2 {
        assert_eq!(get(&mut m, PI), 2);
    }
    m.cpu.msr = MSR_EE;
    at(&mut m, 2);
    assert_eq!(m.cpu.pc, 0x500);
    assert_eq!(m.last_exception.unwrap().srr0, 0x4000);
    set(&mut m, PI, 3);
    assert_eq!(get(&mut m, PI), 0);
    host.0.borrow_mut().switches.reset_pressed = false;
    m.cpu.pc = 0x4000;
    at(&mut m, 3);
    assert_eq!(get(&mut m, PI), 1 << 16);

    assert_eq!(get(&mut m, MI), 0);
    set(&mut m, MI, 0x1122_3344);
    write(&mut m, MI + 0x10, 2, 0xff);
    assert_eq!(read(&mut m, MI + 2, 2), 0x3344);
    assert_eq!(read(&mut m, MI + 0x10, 2), 0xff);
    assert_eq!(get(&mut m, DSP), 0);
    set(&mut m, DSP, 0x8123_4567);
    assert_eq!(get(&mut m, DSP), 0x8123_4567);
    set(&mut m, DSP + 4, u32::MAX);
    assert_eq!(get(&mut m, DSP + 4), 0);
    write(&mut m, MI + 0x1c, 2, u32::MAX);
    write(&mut m, MI + 0x1e, 2, u32::MAX);
    assert_eq!(get(&mut m, MI + 0x1c), 0x001f_0000);
    write(&mut m, DSP + 0x0a, 2, 0xffff);
    assert_eq!(read(&mut m, DSP + 0x0a, 2), 0x09d5);
    assert_eq!(get(&mut m, PI) & 0xc0, 0x40);
    for _ in 0..2 {
        assert_eq!(get(&mut m, DSP + 0x80), 0);
    }
    assert_eq!(m.diagnostics.len(), 1);
}

#[test]
fn compiled_mmio_reads_match_the_bus_and_require_a_readable_dbat() {
    const PI_EA: u32 = 0xcc00_3000;
    const DSP_EA: u32 = 0xcc00_5000;
    let mut m = machine(1_000_000, 1, HardwareConfig::default(), TestHost::default());
    set(&mut m, PI + 4, 0x1234);
    set(&mut m, DSP, 0x8123_4567);
    // DBAT0 takes precedence over an overlapping DBAT1, even with read-only protection.
    m.write_spr(536, 0xcc00_0002).unwrap();
    m.write_spr(537, 0x0c00_0001).unwrap();
    m.write_spr(538, 0xcc00_0002).unwrap();
    m.write_spr(539, 0x0d00_0002).unwrap();
    m.cpu.msr = MSR_DR;
    m.refresh_limits(u64::MAX);
    for address in [PI_EA, PI_EA + 4, DSP_EA] {
        assert_eq!(
            m.fast_load::<4>(0, address),
            Some(read(&mut m, address, 4).into())
        );
        for offset in 0..4 {
            let byte = address + offset;
            assert_eq!(
                m.fast_load::<1>(0, byte),
                Some(read(&mut m, byte, 1).into())
            );
            if offset % 2 == 0 {
                assert_eq!(
                    m.fast_load::<2>(0, byte),
                    Some(read(&mut m, byte, 2).into())
                );
            }
        }
    }
    assert_eq!(m.fast_load::<2>(0, DSP_EA + 4), Some(0));
    assert_eq!(m.fast_load::<2>(0, DSP_EA + 0x0a), Some(0x804));
    assert_eq!(m.fast_load::<2>(0, DSP_EA + 1), None);
    assert_eq!(m.fast_load::<4>(0, DSP_EA + 4), None);
    assert_eq!(m.fast_load::<1>(0, DSP_EA + 6), None);
    assert_eq!(m.fast_load::<1>(0, DSP_EA + 7), None);
    assert_eq!(m.fast_load::<8>(0, PI_EA), None);
    m.cpu.msr = 0;
    assert_eq!(m.fast_load::<2>(0, DSP_EA), None);

    m.cpu.msr = MSR_DR;
    m.write_spr(537, 0x0c00_0000).unwrap();
    assert_eq!(m.fast_load::<2>(0, DSP_EA), None);
    m.refresh_limits(u64::MAX);
    assert_eq!(m.fast_load::<2>(0, DSP_EA), None);
    m.write_spr(537, 0x0c00_0002).unwrap();
    m.cpu.msr |= MSR_PR;
    m.refresh_limits(u64::MAX);
    assert_eq!(m.fast_load::<2>(0, DSP_EA), None);
}

#[test]
fn audio_mask_rate_counter_and_interrupt_timing() {
    let mut m = machine(
        48_000_000,
        1,
        HardwareConfig::default(),
        TestHost::default(),
    );
    for register in [AI, AI + 4, AI + 8, AI + 12] {
        assert_eq!(get(&mut m, register), 0);
    }
    set(&mut m, AI + 4, 0xfedc_ba98);
    set(&mut m, AI + 8, 999);
    assert_eq!(get(&mut m, AI + 4), 0xba98);
    assert_eq!(get(&mut m, AI + 8), 0);
    set(&mut m, AI + 12, 2);
    set(&mut m, AI, 0x15); // 32 kHz, mask enabled, valid bit stored
    at(&mut m, 2_999);
    assert_eq!(get(&mut m, AI + 8), 1);
    assert_eq!(get(&mut m, PI) & 0x20, 0);
    at(&mut m, 3_000);
    assert_eq!(get(&mut m, AI + 8), 2);
    assert_eq!(get(&mut m, AI), 0x1d);
    assert_eq!(get(&mut m, PI) & 0x20, 0x20);
    set(&mut m, PI, 0x20);
    assert_eq!(get(&mut m, PI) & 0x20, 0x20);
    set(&mut m, AI + 12, 3);
    set(&mut m, AI, 0xffff_ffcf); // 48 kHz, clear IRQ, reserved bits discarded
    assert_eq!(get(&mut m, AI), 0x47);
    at(&mut m, 4_000);
    assert_eq!(get(&mut m, AI + 8), 3);
    assert_eq!(get(&mut m, PI) & 0x20, 0x20);
    set(&mut m, AI, 0x28);
    assert_eq!(get(&mut m, AI), 0);
    at(&mut m, 5_000);
    assert_eq!(get(&mut m, AI + 8), 0);
    assert_eq!(get(&mut m, PI) & 0x20, 0);
}

fn command(m: &mut Machine, cmd: u32, offset: u32, size: u32, address: u32) {
    for (reg, value) in [
        (8, cmd),
        (12, offset / 4),
        (16, size),
        (20, address),
        (24, size),
        (28, if size == 0 { 1 } else { 3 }),
    ] {
        set(m, DI + reg, value);
    }
}

#[test]
fn disc_dma_waits_at_the_scheduled_cycle_and_reports_drive_errors() {
    let host = TestHost::default();
    let cfg = HardwareConfig {
        disc_bytes_per_second: 32_000,
        ..HardwareConfig::default()
    };
    let mut m = machine(1_000_000, 1, cfg, host.clone());
    assert_eq!(get(&mut m, DI), 0);
    assert_eq!(get(&mut m, DI + 4), 0);
    set(&mut m, DI + 0x24, 1);
    assert_eq!(get(&mut m, DI + 0x24), 0);
    for offset in [0x14, 0x18] {
        set(&mut m, DI + offset, u32::MAX);
        assert_eq!(get(&mut m, DI + offset), 0x03ff_ffe0);
    }
    set(&mut m, DI, 0x2a);
    command(&mut m, 0xa800_0000, 0x100, 32, 0x1000);
    at(&mut m, 10_999);
    assert_eq!(get(&mut m, DI + 0x1c), 3);
    assert_eq!(m.ram(0x1000, 32), Some([0; 32].as_slice()));
    let request = Stop::Waiting(ReadRequest {
        offset: 0x100,
        address: 0x1000,
        size: 32,
    });
    assert_eq!(m.run(1), request);
    assert_eq!(m.run(100), request);
    assert_eq!(m.time, 11_000);
    let bytes: Vec<_> = (0..32).collect();
    m.complete_read(Ok(&bytes)).unwrap();
    assert_eq!(m.ram(0x1000, 32), Some(bytes.as_slice()));
    assert_eq!(get(&mut m, DI + 0x14), 0x1020);
    assert_eq!(get(&mut m, DI + 0x18), 0);
    assert_eq!(get(&mut m, DI + 0x1c), 2);
    assert_eq!(get(&mut m, PI) & 4, 4);

    set(&mut m, DI, 0x3a);
    command(&mut m, 0xa800_0000, 0x120, 32, 0x1020);
    at(&mut m, 11_999);
    assert_eq!(
        m.run(1),
        Stop::Waiting(ReadRequest {
            offset: 0x120,
            address: 0x1020,
            size: 32
        })
    );
    m.complete_read(Ok(&bytes)).unwrap();
    // A near seek takes a quarter of the full time and a little for the distance.
    command(&mut m, 0xab00_0000, 0xfe0, 0, 0);
    at(&mut m, 14_517);
    assert_eq!(get(&mut m, DI + 0x1c) & 1, 1);
    at(&mut m, 14_518);
    assert_eq!(get(&mut m, DI + 0x1c) & 1, 0);
    // The read that follows starts where the seek ended.
    command(&mut m, 0xa800_0000, 0xfe0, 64, 0x1040);
    at(&mut m, 16_517);
    assert_eq!(get(&mut m, DI) & 4, 0);
    at(&mut m, 16_518);
    assert_eq!(get(&mut m, DI) & 4, 4);
    assert_eq!(m.ram(0x1040, 64), Some([0; 64].as_slice()));
    set(&mut m, DI, 0x3e);
    assert_eq!(get(&mut m, PI) & 4, 0);
    command(&mut m, 0xe000_0000, 0, 0, 0);
    at(&mut m, 35_000);
    assert_eq!(get(&mut m, DI + 0x20), 0x0005_2100);
    command(&mut m, 0xe000_0000, 0, 0, 0);
    at(&mut m, 36_000);
    assert_eq!(get(&mut m, DI + 0x20), 0);
    command(&mut m, 0x1200_0000, 0, 32, 0x1040);
    at(&mut m, 37_000);
    assert_eq!(m.ram(0x1044, 4), Some([0x20, 0x02, 0x04, 0x02].as_slice()));

    set(&mut m, DI, 0x3e);
    set(&mut m, DI + 4, 2);
    host.0.borrow_mut().switches.cover_open = true;
    at(&mut m, 37_001);
    assert_eq!(get(&mut m, DI + 4), 7);
    assert_eq!(get(&mut m, PI) & 4, 4);
    set(&mut m, DI + 4, 7);
    assert_eq!(get(&mut m, DI + 4), 3);
    assert_eq!(get(&mut m, PI) & 4, 0);
    command(&mut m, 0xa800_0040, 0, 32, 0x1060);
    at(&mut m, 48_001);
    command(&mut m, 0xe000_0000, 0, 0, 0);
    at(&mut m, 49_001);
    assert_eq!(get(&mut m, DI + 0x20), 0x0102_3a00);
    host.0.borrow_mut().switches.cover_open = false;
    host.0.borrow_mut().switches.disc_present = false;
    at(&mut m, 49_002);
    assert_eq!(get(&mut m, DI + 4), 6);
    command(&mut m, 0xab00_0000, 0, 0, 0);
    at(&mut m, 59_002);
    command(&mut m, 0xe000_0000, 0, 0, 0);
    at(&mut m, 60_002);
    assert_eq!(get(&mut m, DI + 0x20), 0x0302_3a00);
    set(&mut m, DI, 0x3f);
    assert_eq!(get(&mut m, DI) & 1, 1);
    at(&mut m, 61_002);
    assert_eq!(get(&mut m, DI) & 0x41, 0x40);
}

fn serial_message(m: &mut Machine, port: u32, bytes: &[u8], response: usize) -> Vec<u8> {
    for (i, &byte) in bytes.iter().enumerate() {
        write(m, SI + 0x80 + i as u32, 1, u32::from(byte));
    }
    set(
        m,
        SI + 0x34,
        0xc000_0001 | port << 1 | (response as u32) << 8 | (bytes.len() as u32) << 16,
    );
    let end = m.time + 200;
    at(m, end - 1);
    assert_eq!(get(m, SI + 0x34) & 0x8000_0001, 1);
    at(m, end);
    assert_eq!(get(m, SI + 0x34) & 0x8000_0001, 0x8000_0000);
    assert_eq!(get(m, PI) & 8, 8);
    (0..response)
        .map(|i| read(m, SI + 0x80 + i as u32, 1) as u8)
        .collect()
}

#[test]
fn serial_standard_controller_commands_and_empty_port() {
    let host = TestHost::default();
    let mut m = machine(1_000_000, 1, HardwareConfig::default(), host.clone());
    assert_eq!(get(&mut m, SI + 0x34), 0);
    assert_eq!(get(&mut m, SI + 0x38), 0);
    set(&mut m, SI, u32::MAX);
    assert_eq!(get(&mut m, SI), 0x00ff_ffff);
    set(&mut m, SI + 0x30, u32::MAX);
    assert_eq!(get(&mut m, SI + 0x30), 0x03ff_ffff);
    assert_eq!(serial_message(&mut m, 0, &[0], 3), [9, 0, 0]);
    assert_eq!(serial_message(&mut m, 0, &[0xff], 3), [9, 0, 0]);
    let tails = [
        [0x4b, 0x95, 0xa3, 0xe7],
        [0x49, 0xa6, 0x3a, 0xe7],
        [0x49, 0xa3, 0xed, 0x7d],
        [0x4b, 0x95, 0xa6, 0x3a],
        [0x4b, 0x95, 0xed, 0x7d],
        [0x4b, 0x95, 0xa3, 0xe7],
        [0x4b, 0x95, 0xa3, 0xe7],
        [0x4b, 0x95, 0xa3, 0xe7],
    ];
    for (mode, tail) in tails.into_iter().enumerate() {
        let expected = [[0x24, 0xc9, 0x18, 0x83], tail].concat();
        assert_eq!(
            serial_message(&mut m, 0, &[0x40, mode as u8, 1], 8),
            expected
        );
    }
    assert_eq!(host.0.borrow().rumble, [(0, 1); 8]);
    let rest = [0, 0x80, 128, 128, 128, 128, 0, 0, 0, 0];
    assert_eq!(serial_message(&mut m, 0, &[0x41], 10), rest);
    assert_eq!(serial_message(&mut m, 0, &[0x42, 0, 0], 10), rest);
    assert_eq!(serial_message(&mut m, 0, &[0x40, 3, 2], 8)[0], 4);
    assert_eq!(serial_message(&mut m, 0, &[0x42, 1, 0], 10), [0; 10]);
    assert_eq!(serial_message(&mut m, 1, &[0], 3), [0; 3]);
    assert_eq!(get(&mut m, SI + 0x34) & 0x2000_0000, 0x2000_0000);
    assert_eq!(get(&mut m, SI + 0x38) & 0x0808_0000, 0x0808_0000);
    set(&mut m, SI + 0x38, 0x0808_0000);
    assert_eq!(get(&mut m, SI + 0x38), 0);
    set(&mut m, SI + 0x34, 0x8000_0000);
    assert_eq!(get(&mut m, PI) & 8, 0);
}

fn video(m: &mut Machine, hlw: u32, equ: u32, active: u32, blank: [(u32, u32); 2], display: u32) {
    set(m, VI + 4, hlw);
    for (i, (pre, post)) in blank.into_iter().enumerate() {
        set(m, VI + 0xc + i as u32 * 4, post << 16 | pre);
    }
    set(m, VI, ((active << 4) | equ) << 16 | display | 3);
}

#[test]
fn automatic_controller_polls_have_field_relative_deadlines() {
    fn run() -> Vec<(usize, u64, u64)> {
        let host = TestHost::default();
        let mut m = machine(486_000_000, 1, HardwareConfig::default(), host.clone());
        set(&mut m, SI, 0x0040_0300);
        set(&mut m, SI + 0x30, 2 << 16 | 3 << 8 | 0xc0);
        set(&mut m, SI + 0x34, 0x0800_0000);
        video(&mut m, 10, 1, 5, [(3, 4); 2], 0);
        at(&mut m, 1);
        assert_eq!(get(&mut m, SI + 0x38), 0x2028_0000);
        assert_eq!(get(&mut m, SI + 4), 0x24c9_1883);
        assert_eq!(get(&mut m, SI + 0x38), 0x2028_0000);
        assert_eq!(get(&mut m, SI + 8), 0x4b95_a63a);
        assert_eq!(get(&mut m, SI + 0x10), 0xc000_0000);
        assert_eq!(get(&mut m, PI) & 8, 8);
        get(&mut m, SI + 0x14);
        assert_eq!(get(&mut m, PI) & 8, 0);
        at(&mut m, 7_201);
        let polls = &host.0.borrow().polls;
        assert_eq!(
            polls,
            &[
                (0, 0, 0),
                (1, 0, 0),
                (0, 0, 1_440),
                (1, 0, 1_440),
                (0, 0, 2_880),
                (1, 0, 2_880),
                (0, 1, 7_200),
                (1, 1, 7_200)
            ]
        );
        polls.clone()
    }
    assert_eq!(run(), run());
}

#[test]
fn video_positions_and_compare_edges() {
    let mut m = machine(
        486_000_000,
        1,
        HardwareConfig {
            cable_type: 1,
            ..HardwareConfig::default()
        },
        TestHost::default(),
    );
    assert_eq!(read(&mut m, VI + 0x6e, 2), 1);
    assert_eq!(get(&mut m, VI + 0x2c), 0x0001_0001);
    set(&mut m, VI + 0x30, 0xffff_ffff);
    assert_eq!(get(&mut m, VI + 0x30), 0x17ff_07ff);
    set(&mut m, VI + 0x30, 0x1002_0003);
    video(&mut m, 10, 2, 5, [(6, 3), (5, 4)], 0);
    assert_eq!(get(&mut m, VI) & 3, 1);
    at(&mut m, 791);
    assert_eq!(get(&mut m, VI + 0x2c), 0x0002_0002);
    assert_eq!(get(&mut m, PI) & 0x100, 0);
    at(&mut m, 792);
    assert_eq!(get(&mut m, VI + 0x2c), 0x0002_0003);
    assert_eq!(get(&mut m, PI) & 0x100, 0x100);
    set(&mut m, VI + 0x30, 0x9002_0003);
    assert_eq!(get(&mut m, VI + 0x30), 0x9002_0003);
    set(&mut m, VI + 0x30, 0x1002_0003);
    assert_eq!(get(&mut m, PI) & 0x100, 0);
    write(&mut m, VI + 2, 2, 0);
    at(&mut m, 10_000);
    assert_eq!(get(&mut m, VI + 0x2c), 0x0002_0003);
    write(&mut m, VI + 2, 2, 1);
    at(&mut m, 10_036);
    assert_eq!(get(&mut m, VI + 0x2c), 0x0002_0004);
}

#[test]
fn ten_seconds_of_ntsc_pal50_pal60_and_progressive_timing() {
    for (mode, halves_per_field, n, hlw, equ, active, blank, sample_cycles) in [
        (0, 525, 599, 429, 6, 240, [(24, 3), (25, 2)], 36),
        (0x100, 625, 500, 432, 5, 287, [(35, 1), (36, 0)], 36),
        (0, 525, 599, 429, 6, 240, [(24, 3), (25, 2)], 36),
        (4, 1050, 599, 429, 12, 480, [(48, 6), (50, 4)], 18),
        (0x104, 1250, 500, 432, 10, 574, [(70, 2), (72, 0)], 18),
    ] {
        let host = TestHost::default();
        let mut m = machine(
            486_000_000,
            100_000,
            HardwareConfig::default(),
            host.clone(),
        );
        set(&mut m, VI + 0x1c, 0x8000);
        set(&mut m, VI + 0x24, 0x8000);
        write(&mut m, VI + 0x48, 2, 0x0102);
        write(&mut m, VI + 0x6c, 2, u32::from(sample_cycles == 18));
        video(&mut m, hlw, equ, active, blank, mode);
        at(&mut m, 4_860_000_000);
        let frames = &host.0.borrow().frames;
        assert_eq!(frames.len(), n);
        for (i, frame) in frames.iter().enumerate() {
            let hs = i as u64 * halves_per_field + (halves_per_field - u64::from(blank[i % 2].1));
            assert_eq!(frame.time, hs * u64::from(hlw) * sample_cycles);
        }
    }
}

#[test]
fn interlaced_fields_read_alternate_lines_of_one_buffer() {
    let host = TestHost::default();
    let mut m = machine(486_000_000, 1, HardwareConfig::default(), host.clone());
    let rows = [(16, 235), (64, 96), (128, 160), (235, 16)];
    let pixels: Vec<_> = rows
        .into_iter()
        .flat_map(|(left, right)| [left, 128, right, 128].repeat(8))
        .collect();
    m.write_physical(0x8000, &pixels).unwrap();
    set(&mut m, VI + 0x1c, 0x1000_0400);
    set(&mut m, VI + 0x24, 0x0401);
    write(&mut m, VI + 0x48, 2, 0x0102);
    video(&mut m, 4, 1, 2, [(1, 2); 2], 0);
    at(&mut m, 2_700);

    let observed = host.0.borrow();
    assert_eq!(observed.frames.len(), 2);
    for (even, frame) in observed.frames.iter().enumerate() {
        assert_eq!(frame.even, even != 0);
        assert_eq!((frame.width, frame.height), (16, 2));
        let rows = [(0, 255), (56, 93), (130, 168), (255, 0)];
        let expected: Vec<_> = [rows[even], rows[even + 2]]
            .into_iter()
            .flat_map(|(left, right)| [left, left, left, right, right, right].repeat(8))
            .collect();
        assert_eq!(frame.rgb, expected);
    }
}

#[test]
fn ycbcr_bars_ramp_and_interlaced_buffers_survive_a_byte_snapshot() {
    let host = TestHost::default();
    let mut m = machine(486_000_000, 1, HardwareConfig::default(), host.clone());
    let pairs = [
        [81, 90, 81, 240],
        [145, 54, 145, 34],
        [41, 240, 41, 110],
        [16, 128, 235, 128],
        [64, 128, 96, 128],
        [128, 128, 160, 128],
        [32, 175, 64, 186],
        [192, 64, 220, 120],
    ];
    let pattern: Vec<_> = pairs.into_iter().flatten().collect();
    m.write_physical(0x8000, &pattern).unwrap();
    m.write_physical(0x8020, &pattern.iter().rev().copied().collect::<Vec<_>>())
        .unwrap();
    set(&mut m, VI + 0x1c, 0x8000);
    set(&mut m, VI + 0x24, 0x1000_8020);
    write(&mut m, VI + 0x48, 2, 0x0102);
    video(&mut m, 4, 1, 1, [(1, 2); 2], 0);
    at(&mut m, 880);
    let snapshot = m.save_state().unwrap();
    at(&mut m, 3_800);
    let continued = TestHost::default();
    let mut restored = machine(486_000_000, 1, HardwareConfig::default(), continued.clone());
    restored.restore_state(&snapshot).unwrap();
    assert_eq!(restored.save_state().unwrap(), snapshot);
    at(&mut restored, 3_800);

    let observations = host.0.borrow();
    assert_eq!(observations.frames.len(), 3);
    let odd = &observations.frames[0];
    assert!(!odd.even);
    assert_eq!((odd.width, odd.height, odd.time), (16, 1, 864));
    assert_eq!(
        &odd.rgb[..24],
        &[
            255, 0, 0, 255, 0, 0, 0, 255, 1, 0, 255, 1, 0, 0, 255, 0, 0, 255, 0, 0, 0, 255, 255,
            255,
        ]
    );
    assert_eq!(
        &odd.rgb[24..36],
        &[56, 56, 56, 93, 93, 93, 130, 130, 130, 168, 168, 168]
    );
    let even = &observations.frames[1];
    assert!(even.even);
    assert_eq!(even.time, 2016);
    let even_source: Vec<_> = pattern.iter().rev().copied().collect();
    let expected_even: Vec<_> = even_source
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|[y0, cb, y1, cr]| {
            [*y0, *y1].into_iter().flat_map(|y| {
                let (y, cb, cr) = (i32::from(y), i32::from(*cb), i32::from(*cr));
                [
                    298 * y + 409 * cr - 56_992,
                    298 * y - 100 * cb - 208 * cr + 34_784,
                    298 * y + 516 * cb - 70_688,
                ]
                .map(|value| (value >> 8).clamp(0, 255) as u8)
            })
        })
        .collect();
    assert_eq!(even.rgb, expected_even);
    for (original, resumed) in observations.frames[1..]
        .iter()
        .zip(&continued.0.borrow().frames)
    {
        assert_eq!(
            (original.number, original.time, &original.rgb),
            (resumed.number, resumed.time, &resumed.rgb)
        );
    }
}

fn select(m: &mut Machine, address: u32) {
    set(m, EXI, 0);
    set(m, EXI, 0x104);
    set(m, EXI + 0x10, address);
    set(m, EXI + 0x0c, 0x35); // 4 bytes out
}

fn immediate(m: &mut Machine) -> u32 {
    set(m, EXI + 0x0c, 0x31);
    assert_eq!(get(m, EXI + 0x0c), 0x30);
    get(m, EXI + 0x10)
}

/// A place saved while games still started at clock 0 loads in a session with local time, and
/// its clock goes on from where it was.
#[test]
fn a_state_with_another_clock_start_loads() {
    let clocked = |clock_start| {
        let cfg = HardwareConfig {
            clock_start,
            ..HardwareConfig::default()
        };
        machine(1_000, 1, cfg, TestHost::default())
    };
    let mut old = clocked(0);
    at(&mut old, 2_150);
    let state = old.save_state().unwrap();

    let mut new = clocked(850_000_000);
    new.restore_state(&state).unwrap();
    select(&mut new, 0x2000_0000);
    assert_eq!(immediate(&mut new), 2);
    let mut new = clocked(850_000_000);
    new.resume_state(&state).unwrap();
    select(&mut new, 0x2000_0000);
    assert_eq!(immediate(&mut new), 2);
}

#[test]
fn external_clock_sram_checksum_serial_log_and_transfer_irq() {
    let cfg = HardwareConfig {
        clock_start: 100,
        clock_bias: 0x1122_3344,
        display_offset: -4,
        boot_flags: 1,
        language: 3,
        video_mode: 1,
        stereo: true,
        progressive: true,
        ..HardwareConfig::default()
    };
    let host = TestHost::default();
    let mut m = machine(1_000, 1, cfg, host.clone());
    assert_eq!(get(&mut m, EXI), 0);
    assert_eq!(get(&mut m, EXI + 0x14), 0);
    assert_eq!(immediate(&mut m), u32::MAX);
    select(&mut m, 0x2000_0000);
    assert_eq!(immediate(&mut m), 100);
    at(&mut m, 2_150);
    select(&mut m, 0x2000_0000);
    assert_eq!(immediate(&mut m), 102);
    assert_eq!(get(&mut m, PI) & 16, 16);
    set(&mut m, EXI, 0x10c);
    assert_eq!(get(&mut m, PI) & 16, 0);

    select(&mut m, 0x2000_0100);
    set(&mut m, EXI + 4, 0x8021);
    set(&mut m, EXI + 8, 95);
    assert_eq!(get(&mut m, EXI + 4), 0x8020);
    assert_eq!(get(&mut m, EXI + 8), 64);
    set(&mut m, EXI + 0xc, 3);
    let sram = m.ram(0x8020, 64).unwrap();
    assert_eq!(&sram[..4], &[0x43, 0xec, 0xbc, 0x10]);
    assert_eq!(&sram[12..20], &[0x11, 0x22, 0x33, 0x44, 0xfc, 1, 3, 0x85]);
    assert!(sram[20..].iter().all(|byte| *byte == 0));

    let state = m.save_state().unwrap();
    let mut restored = machine(1_000, 1, HardwareConfig::default(), TestHost::default());
    restored.restore_state(&state).unwrap();
    select(&mut restored, 0x2000_0100);
    set(&mut restored, EXI + 4, 0x8060);
    set(&mut restored, EXI + 8, 64);
    set(&mut restored, EXI + 0xc, 3);
    assert_eq!(restored.ram(0x8060, 64).unwrap()[19], 0x85);

    select(&mut m, 0xa001_0000);
    set(&mut m, EXI + 0x10, u32::from_be_bytes(*b"OK\r!"));
    set(&mut m, EXI + 0xc, 0x35);
    assert_eq!(host.0.borrow().lines, ["OK"]);
    select(&mut m, 0);
    assert_eq!(immediate(&mut m), 0x1717_1717);
    set(&mut m, EXI, 0x2108);
    select(&mut m, 0);
    assert_eq!(immediate(&mut m), 0x1717_1717);
}

#[test]
fn guest_reads_and_decodes_both_ipl_fonts_after_romdis() {
    const SJIS: u32 = 0x001a_ff00;
    const ANSI: u32 = 0x001f_cf00;
    let transfers = [(SJIS, 0x1_0000, ANSI - SJIS), (ANSI, 0x6_0000, 0x3000)];
    let mut program = vec![0x3c60_0c00, 0x6063_6800]; // r3 = EXI channel 0
    for (offset, address, length) in transfers {
        for (register, value) in [
            (0, 0x2130),         // Set ROMDIS, select device 1 at 8 MHz.
            (0x10, offset << 6), // ROM read command.
            (0x0c, 0x35),        // Send the command as an immediate write.
            (0x04, address),
            (0x08, length),
            (0x0c, 3),   // Read by DMA.
            (0, 0x2000), // Deselect.
        ] {
            program.push(0x3c80_0000 | (value >> 16)); // lis r4, value >> 16
            program.push(0x6084_0000 | (value & 0xffff)); // ori r4, r4, value & 0xffff
            program.push(0x9083_0000 | register); // stw r4, register(r3)
        }
    }
    let instructions = program.len() as u64;
    program.push(0x4800_0000); // b .
    let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
    m.attach_gamecube(
        HardwareConfig::default(),
        Vec::new(),
        None,
        TestHost::default(),
    );
    let code: Vec<u8> = program.into_iter().flat_map(u32::to_be_bytes).collect();
    m.write_physical(0x4000, &code).unwrap();
    m.cpu.pc = 0x4000;
    assert_eq!(m.run(instructions), Stop::Budget);
    assert_eq!(m.cpu.pc, 0x4000 + instructions as u32 * 4);

    for ((_, address, len), (kind, first, last, index, cell_width)) in transfers
        .into_iter()
        .zip([(2, 0x8140, 0x9872, 162, 24), (0, 0x20, 0xff, 38, 12)])
    {
        let font = decode_yay0(m.ram(address, len as usize).unwrap());
        let half = |offset| u16::from_be_bytes(font[offset..offset + 2].try_into().unwrap());
        let word =
            |offset| u32::from_be_bytes(font[offset..offset + 4].try_into().unwrap()) as usize;
        assert_eq!((half(0), half(2), half(4)), (kind, first, last));
        assert_eq!((half(16), half(18), half(24)), (cell_width, 24, 0));
        assert_eq!(&font[44..48], &[0, 0x55, 0xaa, 0xff]);
        let width = usize::from(half(30));
        let columns = usize::from(half(26));
        let image = word(36);
        assert_eq!(font.len(), image + word(40) / 2);
        assert_eq!(word(20), width * usize::from(half(32)) / 2);
        assert_eq!(font[usize::from(half(34)) + index], cell_width as u8);

        // F's first row spans both tiles. The second row has ink at the left only.
        let x = index % columns * usize::from(cell_width) + (usize::from(cell_width) - 10) / 2;
        let y = index / columns * 24 + 6;
        let pixel = |x, y| {
            let tile = y / 8 * (width / 8) + x / 8;
            let position = y % 8 * 8 + x % 8;
            (font[image + tile * 16 + position / 4] >> (6 - position % 4 * 2)) & 3
        };
        assert!((x..x + 10).all(|px| pixel(px, y) == 3));
        assert_eq!((pixel(x, y + 2), pixel(x + 9, y + 2)), (3, 0));
    }
}

#[test]
fn exi_uses_owner_font_bytes_and_substitutes_without_a_dump_on_both_consoles() {
    const ANSI: usize = 0x001f_cf00;
    let header = *b"Test";
    let mut rom = vec![0; ANSI + header.len()];
    rom[ANSI..].copy_from_slice(&header);
    for (profile, rom, expected) in [
        (Profile::GameCube, rom, u32::from_be_bytes(header)),
        (Profile::Wii, vec![], u32::from_be_bytes(*b"Yay0")),
    ] {
        let mut m = Machine::new(Config::new(profile), NullBus);
        m.attach_gamecube(HardwareConfig::default(), rom, None, TestHost::default());
        set(&mut m, EXI, 0x2000);
        select(&mut m, (ANSI as u32) << 6);
        assert_eq!(immediate(&mut m), expected);
    }
}

fn decode_yay0(encoded: &[u8]) -> Vec<u8> {
    assert_eq!(&encoded[..4], b"Yay0");
    let word =
        |offset| u32::from_be_bytes(encoded[offset..offset + 4].try_into().unwrap()) as usize;
    let (size, mut link, mut literal) = (word(4), word(8), word(12));
    let mut data = Vec::new();
    for bit in 0.. {
        if data.len() == size {
            break;
        }
        assert!(data.len() < size);
        if encoded[16 + bit / 8] & (0x80 >> (bit % 8)) != 0 {
            data.push(encoded[literal]);
            literal += 1;
        } else {
            let token = u16::from_be_bytes(encoded[link..link + 2].try_into().unwrap());
            link += 2;
            let distance = usize::from(token & 0x0fff) + 1;
            let count = if token >> 12 == 0 {
                let count = usize::from(encoded[literal]) + 18;
                literal += 1;
                count
            } else {
                usize::from(token >> 12) + 2
            };
            for _ in 0..count {
                data.push(data[data.len() - distance]);
            }
        }
    }
    data
}

#[test]
fn same_cycle_video_and_dma_events_follow_guest_scheduling_order() {
    fn capture(inquiry_first: bool) -> Vec<u8> {
        let host = TestHost::default();
        let mut m = machine(486_000_000, 1_000, HardwareConfig::default(), host.clone());
        set(&mut m, VI + 0x1c, 0x8000);
        set(&mut m, VI + 0x24, 0x8000);
        write(&mut m, VI + 0x48, 2, 0x0102);
        video(&mut m, 300, 5, 10, [(10, 1); 2], 0);
        if inquiry_first {
            command(&mut m, 0x1200_0000, 0, 32, 0x8000);
        }
        assert_eq!(m.run(0), Stop::Budget); // Arms VI presentation at 45 * 300 * 36 cycles.
        if !inquiry_first {
            command(&mut m, 0x1200_0000, 0, 32, 0x8000);
        }
        at(&mut m, 486_000); // DI inquiry also takes exactly 1 ms.
        let observations = host.0.borrow();
        assert_eq!(observations.frames[0].time, 486_000);
        observations.frames[0].rgb[..12].to_vec()
    }
    // Inquiry changes bytes 4..7, i.e. the second pair of pixels in the first row.
    assert_eq!(&capture(false)[6..], &[0, 135, 0, 0, 135, 0]);
    assert_eq!(&capture(true)[6..], &[0, 170, 0, 0, 138, 0]);
}

#[test]
fn restore_keeps_a_disc_request_pending_until_host_completion() {
    let cfg = HardwareConfig {
        disc_bytes_per_second: 32_000,
        ..HardwareConfig::default()
    };
    let make = || machine(1_000_000, 1, cfg.clone(), TestHost::default());
    let mut original = make();
    command(&mut original, 0xa800_0040, 0x100, 32, 0x2000);
    let request = Stop::Waiting(ReadRequest {
        offset: 0,
        address: 0x2000,
        size: 32,
    });
    assert_eq!(original.run(11_000), request);
    let pending = original.save_state().unwrap();
    let mut restored = make();
    restored.restore_state(&pending).unwrap();
    assert_eq!(restored.run(20_000), request);
    assert_eq!(restored.time, 11_000);
    for m in [&mut original, &mut restored] {
        m.complete_read(Ok(&[81; 32])).unwrap();
        assert_eq!(m.ram(0x2000, 32).unwrap(), &[81; 32]);
        assert_eq!(get(m, DI + 0x14), 0x2020);
        at(m, 11_100);
    }
    assert_eq!(
        original.save_state().unwrap(),
        restored.save_state().unwrap()
    );
}

#[test]
fn display_comparator_fires_once_per_frame_even_if_reprogrammed() {
    let mut m = machine(
        486_000_000,
        1,
        HardwareConfig::default(),
        TestHost::default(),
    );
    set(&mut m, VI + 0x30, 0x1001_0001);
    video(&mut m, 10, 1, 5, [(3, 4); 2], 0);
    at(&mut m, 1);
    assert_eq!(get(&mut m, VI + 0x30), 0x9001_0001);
    // Move comparator 0 into the upcoming even field, and give comparator 1 the same position.
    set(&mut m, VI + 0x30, 0x100b_0001);
    set(&mut m, VI + 0x34, 0x100b_0001);
    at(&mut m, 7_200);
    assert_eq!(get(&mut m, VI + 0x30), 0x100b_0001);
    assert_eq!(get(&mut m, VI + 0x34), 0x900b_0001);
    at(&mut m, 21_600);
    assert_eq!(get(&mut m, VI + 0x30), 0x900b_0001);
}

#[test]
fn external_connector_latches_both_presence_edges_and_device_irq_rises() {
    let host = TestHost::default();
    let mut m = machine(1_000_000, 1, HardwareConfig::default(), host.clone());
    set(&mut m, EXI + 0x28, 0x400);
    host.0.borrow_mut().external.expansion_present = true;
    at(&mut m, 1);
    assert_eq!(get(&mut m, EXI + 0x28), 0x1c00);
    assert_eq!(get(&mut m, PI) & 16, 16);
    assert_eq!(get(&mut m, EXI) & 0x1000, 0);
    assert_eq!(get(&mut m, EXI + 0x14) & 0x1000, 0);
    set(&mut m, EXI + 0x28, 0xc00);
    assert_eq!(get(&mut m, EXI + 0x28), 0x1400);
    assert_eq!(get(&mut m, PI) & 16, 0);
    host.0.borrow_mut().external.expansion_present = false;
    at(&mut m, 2);
    assert_eq!(get(&mut m, EXI + 0x28), 0xc00);
    set(&mut m, EXI + 0x28, 0xc00);
    set(&mut m, EXI, 1);
    host.0.borrow_mut().external.interrupt[0] = true;
    at(&mut m, 3);
    assert_eq!(get(&mut m, EXI), 3);
    assert_eq!(get(&mut m, PI) & 16, 16);
    set(&mut m, EXI, 3);
    at(&mut m, 4);
    assert_eq!(get(&mut m, PI) & 16, 0);
    host.0.borrow_mut().external.interrupt[0] = false;
    at(&mut m, 5);
    host.0.borrow_mut().external.interrupt[0] = true;
    at(&mut m, 6);
    assert_eq!(get(&mut m, PI) & 16, 16);
}

#[test]
fn gamecube_counts_partial_fifo_port_writes() {
    let mut m = machine(
        486_000_000,
        1,
        HardwareConfig::default(),
        TestHost::default(),
    );
    write(&mut m, 0x0c00_8000, 4, 0x1234_5678);
    write(&mut m, 0x0c00_8000, 2, 0xabcd);
    write(&mut m, 0x0c00_8000, 1, 0x11);
    assert_eq!(m.fifo_bytes(), 7);
    assert!(m.diagnostics.is_empty());
}

#[test]
fn cards_use_both_exi_slots_and_restore_a_timed_erase() {
    use alchemii_card::{Slot, flash_identifier, format, identifier_checksum};

    const A: u32 = EXI;
    const B: u32 = EXI + 0x14;
    fn write_bytes(m: &mut Machine, base: u32, bytes: &[u8]) {
        for &byte in bytes {
            set(m, base + 0x10, u32::from(byte) << 24);
            set(m, base + 0x0c, 5);
        }
    }
    fn read_bytes(m: &mut Machine, base: u32, length: usize) -> Vec<u8> {
        (0..length)
            .map(|_| {
                set(m, base + 0x0c, 1);
                (get(m, base + 0x10) >> 24) as u8
            })
            .collect()
    }
    fn command(m: &mut Machine, base: u32, bytes: &[u8]) {
        set(m, base, 1);
        set(m, base, 0x81);
        write_bytes(m, base, bytes);
    }

    let make = || machine(1_000_000, 1, HardwareConfig::default(), TestHost::default());
    let mut m = make();
    command(&mut m, B, &[0, 0]);
    assert_eq!(get(&mut m, B) & 0x1000, 0);
    assert_eq!(read_bytes(&mut m, B, 4), [0xff; 4]);
    set(&mut m, B, 0);
    for (base, slot, size) in [(A, Slot::A, 4), (B, Slot::B, 8)] {
        let id = flash_identifier(slot, size);
        m.insert_memory_card(slot, format(&id, size).unwrap())
            .unwrap();
        command(&mut m, base, &[0, 0]);
        assert_eq!(get(&mut m, base) & 0x1000, 0x1000);
        assert_eq!(read_bytes(&mut m, base, 4), size.to_be_bytes());
        command(&mut m, base, &[0x85, 0]);
        assert_eq!(read_bytes(&mut m, base, 2), [0, 0]);
        for cmd in [0x87, 0x88, 0x89] {
            command(&mut m, base, &[cmd]);
            assert_eq!(read_bytes(&mut m, base, 1), [0xff]);
        }
    }

    select(&mut m, 0x2000_0100);
    set(&mut m, A + 4, 0x8000);
    set(&mut m, A + 8, 64);
    set(&mut m, A + 0xc, 3);
    let sram = m.ram(0x8000, 64).unwrap();
    for (index, (slot, size)) in [(Slot::A, 4), (Slot::B, 8)].into_iter().enumerate() {
        let id = flash_identifier(slot, size);
        let first = 0x14 + index * 12;
        assert_eq!(sram[first..first + 12], id);
        assert_eq!(sram[0x3a + index], identifier_checksum(&id));
    }

    set(&mut m, A, 8); // Clear the SRAM transfer interrupt before testing card IRQs.
    command(&mut m, B, &[0x81, 1]);
    command(&mut m, B, &[0xf2, 0, 0, 3, 0x7e]);
    m.write_physical(0x8040, &[0x55; 32]).unwrap();
    set(&mut m, B + 4, 0x8040);
    set(&mut m, B + 8, 32);
    set(&mut m, B + 0xc, 7);
    command(&mut m, B, &[0x83, 0]);
    assert_eq!(read_bytes(&mut m, B, 2), [0xc0; 2]);
    at(&mut m, 999);
    assert_eq!(get(&mut m, PI) & 16, 0);
    at(&mut m, 1_000);
    assert_eq!(get(&mut m, PI) & 16, 16);
    assert_eq!(read_bytes(&mut m, B, 1), [0x41]);
    set(&mut m, B, 3);
    assert_eq!(get(&mut m, PI) & 16, 0);
    command(&mut m, B, &[0x52, 0, 0, 3, 0x7e, 0, 0, 0, 0]);
    set(&mut m, B + 4, 0x8040);
    set(&mut m, B + 8, 32);
    set(&mut m, B + 0xc, 3);
    let serial: [u8; 2] = m.memory_cards().unwrap()[1].as_ref().unwrap().image()[..2]
        .try_into()
        .unwrap();
    assert_eq!(
        &m.ram(0x8040, 32).unwrap()[..4],
        &[0x55, 0x55, serial[0], serial[1]]
    );

    command(&mut m, B, &[0xf1, 0, 0]);
    set(&mut m, B, 1);
    at(&mut m, 6_000);
    let state = m.save_state().unwrap();
    let mut restored = make();
    restored.restore_state(&state).unwrap();
    for machine in [&mut m, &mut restored] {
        at(machine, 10_999);
        assert_eq!(get(machine, PI) & 16, 0);
        at(machine, 11_000);
        assert_eq!(get(machine, PI) & 16, 16);
        let card = machine.memory_cards().unwrap()[1].as_ref().unwrap();
        assert!(card.image()[..8192].iter().all(|&byte| byte == 255));
        assert!(card.image()[8192..].iter().any(|&byte| byte != 255));
        command(machine, B, &[0xf4, 0, 0]);
        set(machine, B, 3);
        at(machine, 111_000);
        assert!(
            machine.memory_cards().unwrap()[1]
                .as_ref()
                .unwrap()
                .image()
                .iter()
                .all(|&byte| byte == 255)
        );
    }
    assert_eq!(m.save_state().unwrap(), restored.save_state().unwrap());
}
