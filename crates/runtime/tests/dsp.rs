#![cfg_attr(test, allow(clippy::unwrap_used))]

use alchemii_runtime::{
    AudioBlock, Config, HardwareConfig, Host, INTERFACE_VERSION, Machine, NullBus, Profile, Region,
    RuntimeTable, Stop,
    hw::{AI, DSP, PI},
    ppc::{Access, Fault, MSR_EE, State, Store},
};
use std::{cell::RefCell, rc::Rc};

const LOOP: u32 = 0x4000;
const BRANCH: u32 = 0x4800_0000;
const TABLE: RuntimeTable = RuntimeTable {
    version: INTERFACE_VERSION,
    regions: &[Region {
        module: 0,
        section: 0,
        address: Some(LOOP),
        original: &BRANCH.to_be_bytes(),
        entries: &2u32.to_be_bytes(),
        relocations: &[],
        unresolved_offset: None,
        run: |m, _, deadline| {
            m.compiled_jump(deadline, BRANCH, LOOP, |_| Ok(()));
        },
    }],
};
const AUX_SIZE: u32 = 16 * 1024 * 1024;
const RAM_END: u32 = 24 * 1024 * 1024;
const STARTUP: u32 = 0x8054_4348;
const LOADER: u32 = 0x8071_feed;
const SELECT: u32 = 0x800;
const HALT: u32 = 4;

#[derive(Clone, Default)]
struct Capture {
    log: Rc<RefCell<Vec<String>>>,
    audio: Rc<RefCell<Vec<AudioBlock>>>,
}

impl Host for Capture {
    fn log(&mut self, line: &str) {
        self.log.borrow_mut().push(line.into());
    }
    fn audio(&mut self, block: AudioBlock) {
        self.audio.borrow_mut().push(block);
    }
}

fn machine(hz: u32, profile: Profile, host: Capture, fallback: bool) -> Machine {
    let mut m = Machine::new(
        Config {
            core_hz: hz,
            ..Config::new(profile)
        },
        NullBus,
    );
    m.attach_gamecube(HardwareConfig::default(), vec![], None, host);
    m.write_physical(LOOP, &BRANCH.to_be_bytes()).unwrap();
    m.cpu.pc = LOOP;
    m.install(&TABLE).unwrap();
    m.force_fallback(fallback);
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

fn half(m: &mut Machine, offset: u32) -> u32 {
    read(m, DSP + offset, 2)
}

fn set_half(m: &mut Machine, offset: u32, value: u32) {
    write(m, DSP + offset, 2, value);
}

fn advance(m: &mut Machine, cycles: u64) {
    let end = m.time + cycles;
    assert_eq!(m.run(cycles), Stop::Budget);
    assert_eq!(m.time, end);
}

fn send(m: &mut Machine, mail: u32) {
    write(m, DSP, 4, mail);
}

fn receiving(m: &mut Machine) -> bool {
    half(m, 4) & 0x8000 != 0
}

fn receive(m: &mut Machine) -> u32 {
    read(m, DSP + 4, 4)
}

fn start_aux(m: &mut Machine, main: u32, aux: u32, count: u32) {
    write(m, DSP + 0x20, 4, main);
    write(m, DSP + 0x24, 4, aux);
    write(m, DSP + 0x28, 4, count);
}

fn aux_registers(m: &mut Machine) -> [u32; 3] {
    [0x20, 0x24, 0x28].map(|offset| read(m, DSP + offset, 4))
}

#[test]
fn control_and_mailbox_bits_timing_and_interrupt_delivery() {
    for fallback in [false, true] {
        let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), fallback);
        assert_eq!(half(&mut m, 0x0a), SELECT | HALT);
        // Busy bits cannot be set by writing. Interrupt status is independent of its mask.
        set_half(&mut m, 0x0a, SELECT | HALT | 0x600 | 0xa8);
        assert_eq!(half(&mut m, 0x0a), SELECT | HALT);
        set_half(&mut m, 0x0a, SELECT | HALT | 2);
        assert_eq!(half(&mut m, 0x0a), SELECT | HALT | 0x80);
        assert_eq!(read(&mut m, PI, 4) & 0x40, 0);
        set_half(&mut m, 0x0a, SELECT | HALT | 0x100);
        assert_eq!(read(&mut m, PI, 4) & 0x40, 0x40);
        write(&mut m, PI, 4, 0x40);
        assert_eq!(read(&mut m, PI, 4) & 0x40, 0x40);
        advance(&mut m, 1);
        write(&mut m, PI + 4, 4, 0x40);
        m.cpu.msr = MSR_EE;
        // The enabled, asserted line reaches the CPU at the next service point.
        advance(&mut m, 1);
        assert!(matches!(m.last_exception, Some(record) if record.kind == Fault::External));
        assert_eq!(m.cpu.pc, 0x500);
        m.cpu.pc = LOOP;
        set_half(&mut m, 0x0a, 0x1d5); // mask all, clear DSP status, halt and reset
        assert_eq!(half(&mut m, 0x0a), 0x555);
        assert_eq!(read(&mut m, PI, 4) & 0x40, 0);
        advance(&mut m, 9);
        assert_eq!(half(&mut m, 0x0a), 0x555);
        advance(&mut m, 1);
        assert_eq!(half(&mut m, 0x0a), 0x154);

        set_half(&mut m, 0, 0x81f3);
        assert_eq!(half(&mut m, 0), 0x01f3);
        set_half(&mut m, 2, 0xa001);
        assert_eq!(read(&mut m, DSP, 4), 0x81f3_a001);
        advance(&mut m, 50);
        assert_eq!(half(&mut m, 0), 0x81f3);
        assert!(!receiving(&mut m));

        set_half(&mut m, 0x0a, SELECT | 1);
        assert_eq!(half(&mut m, 0), 0x01f3);
        advance(&mut m, 29);
        assert!(!receiving(&mut m));
        advance(&mut m, 1);
        assert_eq!(half(&mut m, 4), 0x8071);
        assert_eq!(half(&mut m, 4), 0x8071);
        write(&mut m, DSP + 4, 4, 0);
        assert_eq!(receive(&mut m), LOADER);
        assert_eq!(receive(&mut m), LOADER & 0x7fff_ffff);

        send(&mut m, 0x80f3_a001);
        advance(&mut m, 4);
        assert_eq!(half(&mut m, 0), 0x80f3);
        advance(&mut m, 1);
        assert_eq!(half(&mut m, 0), 0x00f3);
        set_half(&mut m, 0x0a, SELECT | 1);
        advance(&mut m, 30);
        assert!(receiving(&mut m));
        set_half(&mut m, 0x0a, SELECT | HALT | 1);
        assert_eq!(receive(&mut m), LOADER & 0x7fff_ffff);
        advance(&mut m, 40);
        assert!(!receiving(&mut m));
        assert_eq!(m.translated == 0, fallback);
        assert_eq!(m.fallback == 0, !fallback);
    }
}

#[test]
fn auxiliary_dma_order_timing_and_memory_edges() {
    for fallback in [false, true] {
        let host = Capture::default();
        let mut m = machine(2_500_000, Profile::Wii, host.clone(), fallback);
        assert_eq!(half(&mut m, 0x16), 1);
        for (offset, value) in [(0x12, 0xffff), (0x16, 0x1122), (0x1a, 0x3456)] {
            set_half(&mut m, offset, value);
            assert_eq!(half(&mut m, offset), value | u32::from(offset == 0x16));
        }

        let original = [0x5a; 96];
        let src = 0x1000_1000;
        m.write_physical(src, &original).unwrap();
        set_half(&mut m, 0x0a, 0x40);
        start_aux(&mut m, src + 1, 0x1f, 0x5f);
        assert_eq!(aux_registers(&mut m), [src, 0, 64]);
        advance(&mut m, 1);
        assert_eq!(half(&mut m, 0x0a) & 0x220, 0x200);
        m.write_physical(src, &[0x3c; 64]).unwrap(); // Data move at completion.
        start_aux(&mut m, 0x1000, 0, 0x8000_0040);
        assert_eq!(m.ram(0x1000, 64).unwrap(), &[0; 64]);
        advance(&mut m, 1);
        assert_eq!(half(&mut m, 0x0a) & 0x220, 0x220);
        assert_eq!(read(&mut m, PI, 4) & 0x40, 0x40);
        set_half(&mut m, 0x0a, 0x20); // W1C status, disable mask
        assert_eq!(read(&mut m, PI, 4) & 0x40, 0);
        advance(&mut m, 1);
        assert_eq!(m.ram(0x1000, 64).unwrap(), &[0; 64]);
        advance(&mut m, 1);
        assert_eq!(m.ram(0x1000, 64).unwrap(), &[0x3c; 64]);
        assert_eq!(half(&mut m, 0x0a) & 0x220, 0x20);
        assert_eq!(aux_registers(&mut m), [0x1040, 64, 0]);
        set_half(&mut m, 0x0a, 0x20);
        let now = m.time;
        start_aux(&mut m, u32::MAX, u32::MAX, 31);
        assert_eq!(half(&mut m, 0x0a) & 0x220, 0x20);
        assert_eq!(m.time, now);

        // The final backed ARAM block is written. Beyond it reads produce zero.
        start_aux(&mut m, src + 64, AUX_SIZE - 32, 64);
        advance(&mut m, 2);
        start_aux(&mut m, 0x1200, AUX_SIZE - 32, 0x8000_0040);
        advance(&mut m, 2);
        assert_eq!(m.ram(0x1200, 32).unwrap(), &[0x5a; 32]);
        assert_eq!(m.ram(0x1220, 32).unwrap(), &[0; 32]);
        start_aux(&mut m, 0x1200, AUX_SIZE, 0x8000_0020);
        advance(&mut m, 1);
        assert_eq!(m.ram(0x1200, 32).unwrap(), &[0; 32]);

        // A transfer across the end of main RAM writes only the valid prefix.
        start_aux(&mut m, RAM_END - 32, 0, 0x8000_0040);
        advance(&mut m, 2);
        assert_eq!(m.ram(RAM_END - 32, 32).unwrap(), &[0x3c; 32]);
        assert_eq!(aux_registers(&mut m), [RAM_END, 32, 0]);
        start_aux(&mut m, RAM_END, 0, 32);
        advance(&mut m, 1);
        assert_eq!(aux_registers(&mut m), [RAM_END, 0, 0]);
        assert_eq!(
            host.log.borrow().as_slice(),
            ["DSP auxiliary DMA stopped at unmapped main memory 0x01800000"; 2]
        );
    }
}

#[test]
fn auxiliary_dma_round_trips_all_sixteen_mib() {
    for fallback in [false, true] {
        let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), fallback);
        let bytes: Vec<u8> = (0..AUX_SIZE)
            .map(|i| (i ^ (i >> 8) ^ (i >> 16)) as u8)
            .collect();
        m.write_physical(0x100000, &bytes).unwrap();
        start_aux(&mut m, 0x100000, 0, AUX_SIZE);
        let duration = u64::from(AUX_SIZE / 32 * 2).div_ceil(5);
        advance(&mut m, duration);
        let overwritten = vec![0xff; AUX_SIZE as usize];
        m.write_physical(0x100000, &overwritten).unwrap();
        start_aux(&mut m, 0x100000, 0, 0x8000_0000 | AUX_SIZE);
        advance(&mut m, duration - 1);
        assert_eq!(m.ram(0x100000, 32).unwrap(), &[0xff; 32]);
        advance(&mut m, 1);
        assert_eq!(m.ram(0x100000, bytes.len()).unwrap(), &bytes);
        assert_eq!(aux_registers(&mut m), [0x1100000, AUX_SIZE, 0]);
    }
}

#[test]
fn audio_dma_samples_rate_reload_stop_and_empty_loop() {
    for fallback in [false, true] {
        let capture = Capture::default();
        let mut m = machine(48_000_000, Profile::Wii, capture.clone(), fallback);
        let samples = |base: i16| std::array::from_fn(|i| [base + i as i16, -base - i as i16]);
        for (address, first) in [(0x1000, 64), (0x1020, 128), (0x1080, 256)] {
            let bytes: Vec<_> = samples(first)
                .into_iter()
                .flatten()
                .flat_map(i16::to_be_bytes)
                .collect();
            m.write_physical(address, &bytes).unwrap();
        }
        write(&mut m, DSP + 0x30, 4, 0x1000);
        set_half(&mut m, 0x36, 0x8002);
        assert_eq!(half(&mut m, 0x3a), 2);
        assert_eq!(half(&mut m, 0x0a) & 8, 8);
        assert_eq!(read(&mut m, PI, 4) & 0x40, 0);
        set_half(&mut m, 0x0a, 0x10);
        assert_eq!(read(&mut m, PI, 4) & 0x40, 0x40);
        set_half(&mut m, 0x0a, 0x18);
        advance(&mut m, 7999);
        assert_eq!(half(&mut m, 0x3a), 2);
        write(&mut m, AI + 0x0100_0000, 4, 1 << 6);
        advance(&mut m, 1);
        assert_eq!(half(&mut m, 0x3a), 1);
        assert_eq!(half(&mut m, 0x0a) & 8, 0);

        write(&mut m, DSP + 0x30, 4, 0x1080);
        set_half(&mut m, 0x36, 0x8003);
        advance(&mut m, 11_999);
        assert_eq!(half(&mut m, 0x3a), 1);
        advance(&mut m, 1);
        assert_eq!(half(&mut m, 0x3a), 3);
        assert_eq!(read(&mut m, PI, 4) & 0x40, 0x40);
        set_half(&mut m, 0x36, 0);
        advance(&mut m, 11_999);
        assert_eq!(half(&mut m, 0x3a), 3);
        advance(&mut m, 1);
        assert_eq!(half(&mut m, 0x3a), 0);
        assert_eq!(
            capture.audio.borrow().as_slice(),
            [
                AudioBlock {
                    time: 0,
                    rate: 48_000,
                    samples: samples(64)
                },
                AudioBlock {
                    time: 8000,
                    rate: 32_000,
                    samples: samples(128)
                },
                AudioBlock {
                    time: 20_000,
                    rate: 32_000,
                    samples: samples(256)
                },
            ]
        );

        set_half(&mut m, 0x0a, 0x18);
        set_half(&mut m, 0x36, 0x8000);
        assert_eq!(half(&mut m, 0x3a), 0);
        assert_eq!(read(&mut m, PI, 4) & 0x40, 0x40);
        set_half(&mut m, 0x0a, 0x18);
        set_half(&mut m, 0x36, 0x8001);
        advance(&mut m, 40_000);
        assert_eq!(half(&mut m, 0x3a), 0);
        assert_eq!(read(&mut m, PI, 4) & 0x40, 0);
        assert_eq!(capture.audio.borrow().len(), 3);
    }
}

#[test]
fn audio_dma_restarted_with_length_zero_inside_a_block_stays_at_zero() {
    for fallback in [false, true] {
        let capture = Capture::default();
        let mut m = machine(48_000_000, Profile::Wii, capture.clone(), fallback);
        set_half(&mut m, 0x36, 0x8002);
        advance(&mut m, 100);
        set_half(&mut m, 0x36, 0);
        set_half(&mut m, 0x36, 0x8000);
        assert_eq!(half(&mut m, 0x3a), 0);
        advance(&mut m, 40_000);
        assert_eq!(half(&mut m, 0x3a), 0);
        assert_eq!(capture.audio.borrow().len(), 1);

        // The next start is a normal one.
        set_half(&mut m, 0x36, 0);
        set_half(&mut m, 0x36, 0x8001);
        assert_eq!(half(&mut m, 0x3a), 1);
        assert_eq!(capture.audio.borrow().len(), 2);
    }
}

fn scenario(fallback: bool, restore: bool) -> (Vec<String>, Vec<AudioBlock>) {
    let capture = Capture::default();
    let make = || {
        let mut m = machine(1_000_000, Profile::GameCube, capture.clone(), fallback);
        m.configure_dsp(true, None, None).unwrap();
        m
    };
    let mut m = make();
    let checkpoint = |m: &mut Machine| {
        if restore {
            let state = m.save_state().unwrap();
            let mut restored = make();
            restored.restore_state(&state).unwrap();
            assert_eq!(restored.save_state().unwrap(), state);
            *m = restored;
        }
    };

    set_half(&mut m, 0x0a, HALT | 1); // concurrent reset and startup load
    m.write_physical(0x1000, &[0x17; 64]).unwrap();
    start_aux(&mut m, 0x1000, 0, 2048);
    start_aux(&mut m, 0x1800, 0, 0x8000_0040);
    write(&mut m, DSP + 0x30, 4, 0x1800);
    set_half(&mut m, 0x36, 0x8001);
    checkpoint(&mut m);
    advance(&mut m, 10);
    set_half(&mut m, 0x0a, 0);
    checkpoint(&mut m); // greeting scheduled
    advance(&mut m, 20);
    checkpoint(&mut m); // greeting pending
    assert_eq!(receive(&mut m), STARTUP);
    assert_eq!(m.ram(0x1800, 64).unwrap(), &[0x17; 64]);
    set_half(&mut m, 0x0a, SELECT | 1);
    advance(&mut m, 30);
    assert_eq!(receive(&mut m), LOADER);

    for (command, value) in [
        (0x1234, 1),
        (0x1234, 2),
        (0x80f3_a001, 0xc400_2000),
        (0x80f3_a002, 3),
        (0x80f3_b002, 0xffff),
        (0x80f3_c002, 0x20),
        (0x80f3_d001, 0x40),
    ] {
        send(&mut m, command);
        advance(&mut m, 5);
        assert_eq!(half(&mut m, 0) & 0x8000, 0);
        send(&mut m, value);
        if command == 0x80f3_d001 {
            m.write_physical(0x2000, b"abc").unwrap();
            checkpoint(&mut m); // value mail and loader state pending
        }
        advance(&mut m, 5);
    }
    checkpoint(&mut m); // completed upload and running stub
    send(&mut m, 0x1111_aabb);
    advance(&mut m, 5);
    assert_eq!(half(&mut m, 0) & 0x8000, 0);
    assert!(!receiving(&mut m));
    send(&mut m, 0x1111_aabb);
    advance(&mut m, 5);
    advance(&mut m, 39);
    assert!(!receiving(&mut m));
    set_half(&mut m, 0x0a, SELECT | 0x100);
    advance(&mut m, 1);
    assert_eq!(receive(&mut m), 0xdcd1_0000);
    assert_eq!(read(&mut m, PI, 4) & 0x40, 0x40);
    set_half(&mut m, 0x0a, SELECT | 0x180);
    send(&mut m, 0xbabe_1234);
    advance(&mut m, 5);
    checkpoint(&mut m);
    send(&mut m, 0xcdd1_0003); // A value, even when it looks like a command.
    advance(&mut m, 5);
    send(&mut m, 0xcdd1_0001);
    advance(&mut m, 5);
    checkpoint(&mut m);
    advance(&mut m, 50);
    assert_eq!(receive(&mut m), 0xdcd1_0001);
    advance(&mut m, 1944);
    assert!(!receiving(&mut m));
    advance(&mut m, 1);
    assert_eq!(receive(&mut m), 0xdcd1_0002);
    send(&mut m, 0xcdd1_0002);
    advance(&mut m, 5);
    assert_eq!(receive(&mut m), LOADER);
    for mail in [0x80f3_d001, 0] {
        send(&mut m, mail);
        advance(&mut m, 5);
    }
    set_half(&mut m, 0x0a, 0);
    send(&mut m, 0xcdd1_0003);
    advance(&mut m, 25);
    assert_eq!(receive(&mut m), STARTUP);
    assert_eq!(m.translated == 0, fallback);
    assert_eq!(m.fallback == 0, !fallback);
    (capture.log.take(), capture.audio.take())
}

#[test]
fn dsp_save_restore_preserves_each_pending_activity() {
    let baseline = scenario(false, false);
    assert_eq!(
        baseline.0,
        [
            "DSP unknown loader command 0x00001234",
            "DSP upload length=3 sha256=ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad destination=0x20 start=0x40",
            "DSP unhandled program mail 0x1111aabb",
            "DSP upload length=0 sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 destination=0x0 start=0x0",
        ]
    );
    for fallback in [false, true] {
        assert_eq!(scenario(fallback, true), baseline);
    }
}

#[test]
fn dsp_dma_disc_and_external_address_registers_use_console_width() {
    for (profile, physical) in [(Profile::GameCube, 0x2000), (Profile::Wii, 0x1000_2000)] {
        let mut m = machine(1_000_000, profile, Capture::default(), true);
        let alias = if profile == Profile::GameCube {
            0xe400_2000
        } else {
            0xf000_2000
        };
        m.write_physical(physical, &[0x77; 32]).unwrap();
        start_aux(&mut m, alias, 0, 32);
        assert_eq!(aux_registers(&mut m)[0], physical);
        advance(&mut m, 1);
        start_aux(&mut m, alias + 32, 0, 0x8000_0020);
        advance(&mut m, 1);
        assert_eq!(m.ram(physical + 32, 32).unwrap(), [0x77; 32]);
        for address in [DSP + 0x30, 0x0c00_6014, 0x0c00_6804] {
            write(&mut m, address, 4, alias | 31);
            assert_eq!(read(&mut m, address, 4), physical);
        }
    }
}

fn start_loader(m: &mut Machine) {
    set_half(m, 0x0a, SELECT);
    advance(m, 20);
    assert_eq!(receive(m), LOADER);
}

fn upload(m: &mut Machine, program: &[u16], destination: u16, start: u16) {
    upload_from(m, program, 0x8000_8000, destination, start);
}

fn upload_from(m: &mut Machine, program: &[u16], source: u32, destination: u16, start: u16) {
    let bytes = program
        .iter()
        .copied()
        .flat_map(u16::to_be_bytes)
        .collect::<Vec<_>>();
    m.write_physical(source & 0x03ff_ffff, &bytes).unwrap();
    for mail in [
        0x80f3_a001,
        source,
        0x80f3_a002,
        bytes.len() as u32,
        0x80f3_c002,
        u32::from(destination),
        0x80f3_d001,
        u32::from(start),
    ] {
        send(m, mail);
        advance(m, 5);
        assert_eq!(half(m, 0) & 0x8000, 0);
    }
}

fn snapshot_metadata(m: &mut Machine) -> serde_json::Value {
    let state = m.save_state().unwrap();
    let length = u32::from_be_bytes(state[8..12].try_into().unwrap()) as usize;
    serde_json::from_slice(&state[12..12 + length]).unwrap()
}

#[test]
fn polling_skips_and_replays_exactly_after_mail_and_interrupt() {
    check_polling_replay(false);
}

#[test]
fn polling_with_an_accumulator_clear_batches_and_replays_at_the_same_cycles() {
    check_polling_replay(true);
}

fn check_polling_replay(clear_accumulator: bool) {
    const START: u16 = 0x20;
    let mut program = vec![0; usize::from(START)];
    program[14..21].copy_from_slice(&[0x16fc, 0x1234, 0x16fd, 0x5678, 0x16fb, 1, 0x02ff]);
    program.push(0x1305); // EIE
    if clear_accumulator {
        program.push(0x8100); // CLR ac0, with no parallel operation
    }
    program.extend([
        0x00de,
        0xfffe,
        0x02c0,
        0x8000,
        0x029c,
        START + 1,
        0x00d8,
        0xffff,
        0x16fc,
        0x2345,
        0x00f8,
        0xfffd,
        0x0021,
    ]);
    let build = || machine(1_000_000, Profile::GameCube, Capture::default(), false);
    let mut original = build();
    start_loader(&mut original);
    upload(&mut original, &program, 0, START);
    write(&mut original, PI + 4, 4, 0x40);
    set_half(&mut original, 0x0a, SELECT | 0x100);
    advance(&mut original, 4096);
    if clear_accumulator {
        let metadata = snapshot_metadata(&mut original);
        let dsp = &metadata["hardware"]["dsp_interface"];
        assert_eq!(dsp["wait_period"], 4);
        assert_eq!(dsp["wait_counts_as_execution"], true);
        assert!(dsp["next_step"].as_u64().unwrap() < original.time);
    }
    let state = original.save_state().unwrap();
    let mut restored = build();
    restored.restore_state(&state).unwrap();
    assert_eq!(state, restored.save_state().unwrap());

    for m in [&mut original, &mut restored] {
        assert!(!receiving(m));
        let before = snapshot_metadata(m);
        let counts = &before["hardware"]["dsp_interface"]["execution"];
        if clear_accumulator {
            assert_eq!(counts["skipped"], 0);
            assert!(counts["instructions"].as_u64().unwrap() > 600);
        } else {
            assert!(counts["skipped"].as_u64().unwrap() > 600);
        }
        let interrupt_cycle = (m.time / 6 + 1) * 6 + 3 * 6;
        set_half(m, 0x0a, SELECT | 0x102);
        m.cpu.msr = MSR_EE;
        advance(m, interrupt_cycle - m.time - 1);
        assert!(m.last_exception.is_none());
        assert_eq!(read(m, PI, 4) & 0x40, 0);
        advance(m, 1);
        assert!(
            matches!(m.last_exception, Some(record) if record.kind == Fault::External && record.time == interrupt_cycle)
        );
        m.cpu.pc = LOOP;
        assert_eq!(receive(m), 0x9234_5678);
        set_half(m, 0x0a, SELECT | 0x180);
        send(m, 0x1111_aaaa);
        advance(m, 80);
        assert_eq!(receive(m), 0xa345_aaaa);
        assert_eq!(half(m, 0x0a), SELECT | 0x100 | HALT);
    }
    assert_eq!(
        original.save_state().unwrap(),
        restored.save_state().unwrap()
    );
}

#[test]
fn partial_static_waits_preserve_instruction_accounting_across_checkpoints() {
    for clear_accumulator in [false, true] {
        let program = static_wait_program(clear_accumulator);
        let mut machines =
            [true, true, false].map(|batched| dsp_scheduler_machine(&program, 0x20, batched).0);
        // The first checkpoint stops all three machines inside the wait body.
        // Sample before and after later checkpoints as well as in a long budget.
        let mut previous = 0;
        for target in [4096, 8191, 8192, 8197, 12_289, 40_963, 81_899] {
            let [batched, checkpointed, stepped] = &mut machines;
            let budget = target - batched.time;
            advance(batched, budget);
            advance(stepped, budget);
            for boundary in (previous / 4096 + 1..)
                .map(|n| n * 4096)
                .take_while(|&t| t < target)
            {
                let budget = boundary - checkpointed.time;
                advance(checkpointed, budget);
            }
            let budget = target - checkpointed.time;
            advance(checkpointed, budget);
            let snapshot =
                |m: &mut Machine| snapshot_metadata(m)["hardware"]["dsp_interface"].clone();
            let state = snapshot(batched);
            assert_eq!(state, snapshot(checkpointed), "checkpoint run at {target}");
            assert_eq!(state, snapshot(stepped), "stepwise run at {target}");
            if target == 4096 {
                assert!(state["wait_period"].is_null());
                assert_ne!(state["core"]["pc"], 0x21);
            }
            assert_eq!(
                state["execution"]["skipped"].as_u64().unwrap() == 0,
                clear_accumulator
            );
            previous = target;
        }
    }
}

#[test]
fn partial_static_waits_observe_mail_and_irq_at_the_next_dsp_slot() {
    for clear_accumulator in [false, true] {
        let program = static_wait_program(clear_accumulator);
        for interrupt in [false, true] {
            for batched in [true, false] {
                let (mut m, _) = dsp_scheduler_machine(&program, 0x20, batched);
                // Establish the wait, then sync exactly one slot (NOP) past its head.
                let period = if clear_accumulator { 6 } else { 5 };
                let first = (m.time / 6 + 1) * 6;
                let phase = first + (period + 1) * 6;
                let until_phase = phase - m.time;
                advance(&mut m, until_phase);
                assert!(!receiving(&mut m));
                let delivery = if interrupt {
                    set_half(&mut m, 0x0a, SELECT | 0x102);
                    // Exception entry executes the vector's first instruction.
                    phase + 3 * 6
                } else {
                    send(&mut m, 0x1111_aaaa);
                    // Finish the body, take the fallthrough, read mail low and reply.
                    phase + (period + 2) * 6
                };
                advance(&mut m, delivery - phase - 1);
                assert!(!receiving(&mut m));
                advance(&mut m, 1);
                assert!(receiving(&mut m));
                assert_eq!(
                    receive(&mut m),
                    if interrupt { 0x9234_5678 } else { 0xa345_aaaa }
                );
                let state = snapshot_metadata(&mut m);
                let counts = &state["hardware"]["dsp_interface"]["execution"];
                assert_eq!(counts["cpu_interrupts_taken"], u64::from(interrupt));
                assert_eq!(counts["skipped"], 0);
            }
        }
    }
}

fn static_wait_program(clear_accumulator: bool) -> Vec<u16> {
    let mut program = vec![0; 0x20];
    program[14..21].copy_from_slice(&[0x16fc, 0x1234, 0x16fd, 0x5678, 0x16fb, 1, 0x02ff]);
    program.extend([0x1305, 0x0000]); // EIE, then the wait head (NOP).
    if clear_accumulator {
        program.push(0x8100);
    }
    program.extend([
        0x00de, 0xfffe, // LR ac0.m, CPU mail high
        0x02c0, 0x8000, // ANDT pending bit
        0x0000, 0x029c, 0x0021, // NOP, JLNZ to the wait head
        0x00d8, 0xffff, // LR ax0.l, CPU mail low
        0x16fc, 0x2345, // Stage reply high
        0x00f8, 0xfffd, // Send reply
        0x0021,
    ]);
    program
}

#[test]
fn irom_handoff_preserves_memory_and_optional_images_execute() {
    let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
    start_loader(&mut m);
    upload(
        &mut m,
        &[0x0080, 0xbeef, 0x00e0, 0x0080, 0x029f, 0x8000],
        0,
        0,
    );
    advance(&mut m, 60);
    assert_eq!(receive(&mut m), LOADER);
    upload(
        &mut m,
        &[0x00c0, 0x0080, 0x00e0, 0xfffd, 0x02bf, 0x8123],
        0x20,
        0x20,
    );
    advance(&mut m, 60);
    assert_eq!(receive(&mut m), 0x8000_beef);
    let meta = snapshot_metadata(&mut m);
    let irom = &meta["hardware"]["dsp_interface"]["execution"]["irom"];
    assert_eq!(irom["32768"]["count"], 1);
    assert_eq!(irom["33059"]["count"], 1);
    assert_eq!(irom["33059"]["caller"], 0x24);
    assert_eq!(irom["33059"]["call_stack"][0], 0x26);
    assert_eq!(irom["33059"]["registers"][0], 0xbeef);
    assert_eq!(
        meta["hardware"]["dsp_interface"]["execution"]["missing_irom"]["33059"],
        1
    );

    let mut rom = vec![0; 4096];
    rom[..7].copy_from_slice(&[0x00c0, 0x1000, 0x00e0, 0xfffd, 0x0021, 0, 0]);
    let mut coefficients = vec![0; 2048];
    coefficients[0] = 0x7654;
    let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
    assert!(
        m.configure_dsp(false, Some(&rom[1..]), Some(&coefficients))
            .is_err()
    );
    m.configure_dsp(false, Some(&rom), Some(&coefficients))
        .unwrap();
    start_loader(&mut m);
    upload(&mut m, &[], 0, 0x8000);
    advance(&mut m, 60);
    assert_eq!(receive(&mut m), 0x8000_7654);
    assert_eq!(half(&mut m, 0x0a), SELECT | HALT);
}

#[test]
fn random_uploaded_programs_yield_to_the_cpu_budget() {
    let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
    let mut random = 558_217_u32;
    for _ in 0..12 {
        set_half(&mut m, 0x0a, SELECT | 1);
        advance(&mut m, 10);
        start_loader(&mut m);
        let words: Vec<_> = (0..4096)
            .map(|_| {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (random >> 16) as u16
            })
            .collect();
        upload(&mut m, &words, 0, 0);
        advance(&mut m, 12_288);
    }
}

#[test]
fn rom_mix_charges_guest_cycles_and_supplied_ret_takes_precedence() {
    for (entry, slots) in [(0x81f9, 200), (0x80e7, 400), (0x845d, 280), (0x8282, 560)] {
        for supplied in [false, true] {
            let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
            if supplied {
                m.configure_dsp(false, Some(&[0x02df; 4096]), None).unwrap();
            }
            start_loader(&mut m);
            upload(&mut m, &[0x02bf, entry, 0x16fd, 0xbeef, 0x0021], 0, 0);
            let call_cycle = (m.time / 6 + 1) * 6;
            let mail_cycle = call_cycle + (1 + if supplied { 1 } else { slots }) * 6;
            let until_mail = mail_cycle - m.time;
            advance(&mut m, until_mail - 1);
            assert_eq!(m.time, mail_cycle - 1);
            assert!(!receiving(&mut m));
            advance(&mut m, 1);
            assert_eq!(receive(&mut m), 0x8000_beef);
        }
    }
}

#[test]
fn rom_loader_fixture_preserves_data_memory() {
    let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
    start_loader(&mut m);
    upload(
        &mut m,
        &[0x0080, 0xbeef, 0x00e0, 0x0300, 0x029f, 0x8000],
        0,
        0,
    );
    advance(&mut m, 60);
    assert_eq!(receive(&mut m), LOADER);
    let before = snapshot_metadata(&mut m);
    upload_from(&mut m, &[0x0021, 0x0022], 0x10000, 0x0200, 0x0201);
    let state = snapshot_metadata(&mut m);
    let dsp = &state["hardware"]["dsp_interface"];
    assert_eq!(dsp["core"]["imem"][0x0200], 0x0021);
    assert_eq!(dsp["core"]["imem"][0x0201], 0x0022);
    assert_eq!(dsp["core"]["pc"], 0x0201);
    assert_eq!(dsp["uploads"][1]["length"], 4);
    assert_eq!(dsp["uploads"][1]["destination"], 0x0200);
    assert_eq!(dsp["uploads"][1]["start"], 0x0201);
    assert_eq!(dsp["core"]["dmem"][0x0300], 0xbeef);
    assert_eq!(
        dsp["core"]["dmem"],
        before["hardware"]["dsp_interface"]["core"]["dmem"]
    );
}

#[test]
fn rom_program_switch_copies_each_transfer_and_retains_registers() {
    for (instructions, data, source, data_source, instruction_destination, data_destination) in [
        (false, false, 0x10000, 0x10010, 0x0200, 0x0300),
        (true, false, 0x10000, 0x10010, 0x0200, 0x0300),
        (false, true, 0x10000, 0x10010, 0x0200, 0x0300),
        (true, true, 0x10000, 0x10010, 0x0200, 0x0300),
        (true, true, RAM_END, RAM_END + 0x10, 0x0200, 0x0300),
        (true, true, 0x10000, 0x10010, 0x0fff, 0x1000),
    ] {
        let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
        m.write_physical(0x10000, &[0x00, 0x21, 0x00, 0x22])
            .unwrap();
        m.write_physical(0x10010, &[0x12, 0x34, 0xab, 0xcd])
            .unwrap();

        let mut program = vec![
            0x02bf,
            0x0004, // Leave a return address for the switch to discard.
            0x0021,
            0,
            0x0081,
            0x7654,
            0x00e1,
            0x0300,
            0x00e1,
            0x0301,
            0x0080,
            0x0200,
            0x0084,
            (source >> 16) as u16,
            0x0085,
            source as u16,
            0x0086,
            instruction_destination,
            0x0087,
            if instructions { 4 } else { 0 },
            0x0098,
            data_source as u16,
            0x009a,
            (data_source >> 16) as u16,
            0x0099,
            if data { 4 } else { 0 },
            0x009b,
            data_destination,
            0x029f,
            0x80b5,
        ];
        program.resize(0x0202, 0);
        program[0x0200..0x0202].copy_from_slice(&[0x0021, 0x3333]);
        start_loader(&mut m);
        upload(&mut m, &program, 0, 0);

        let switch_cycle = (m.time / 6 + 1) * 6 + 14 * 6;
        let until_switch = switch_cycle - m.time;
        advance(&mut m, until_switch);
        half(&mut m, 0x0a);
        let meta = snapshot_metadata(&mut m);
        let dsp = &meta["hardware"]["dsp_interface"];
        let core = &dsp["core"];
        let source_unmapped = source == RAM_END;
        let destination_unmapped = instruction_destination == 0x0fff;
        let copy_code = instructions && !source_unmapped && !destination_unmapped;
        let copy_data = data && !source_unmapped && !destination_unmapped;
        assert_eq!(core["pc"], 0x0200);
        assert_eq!(core["regs"]["ar"][1], 0x7654);
        assert_eq!(core["regs"]["ax_h"][0], data_source >> 16);
        assert!(
            core["regs"]["stacks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|stack| stack["len"] == 0)
        );
        assert_eq!(core["imem"][0x0200], 0x0021);
        assert_eq!(
            core["imem"][0x0201],
            if copy_code { 0x0022 } else { 0x3333 }
        );
        if destination_unmapped {
            assert_eq!(core["imem"][0x0fff], 0x0021);
        }
        assert_eq!(
            core["dmem"][0x0300],
            if copy_data { 0x1234 } else { 0x7654 }
        );
        assert_eq!(
            core["dmem"][0x0301],
            if copy_data { 0xabcd } else { 0x7654 }
        );

        let upload = &dsp["uploads"][1];
        assert_eq!(upload["start"], 0x0200);
        assert_eq!(
            upload["switch"]["instruction_bytes_copied"],
            if copy_code {
                4
            } else if destination_unmapped {
                2
            } else {
                0
            }
        );
        assert_eq!(
            upload["switch"]["data_bytes_copied"],
            if copy_data { 4 } else { 0 }
        );
        assert_eq!(
            dsp["execution"]["unmapped_dma"],
            if source_unmapped || destination_unmapped {
                2
            } else {
                0
            }
        );
        advance(&mut m, 6);
        assert_ne!(half(&mut m, 0x0a) & HALT, 0);
    }
}

fn write_dsp_words(m: &mut Machine, address: u32, words: &[u16]) {
    let bytes: Vec<_> = words.iter().copied().flat_map(u16::to_be_bytes).collect();
    m.write_physical(address, &bytes).unwrap();
}

#[test]
fn rom_mix_aux_send_precedes_split_and_aliased_returns() {
    for return_address in [0x1000, 0x2000] {
        let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
        let mut program = vec![
            0x0098, 8191, // LRI AX0L, first post-envelope sample
            0x00f8, 0x0100, // SR input
            0x0098, 0x8000, // LRI AX0L, unity volume
            0x00f8, 0x0020, // SR volume, followed by zero step
            0x0080, 0x0100, // AR0 input
            0x0081, 0x0020, // AR1 volume
        ];
        for aux_plane in [0x0300, 0x0340, 0x0380] {
            program.extend([0x0082, aux_plane, 0x0083, aux_plane, 0x02bf, 0x81f9]);
        }
        program.extend([
            0x16ce,
            0, // DSMAH
            0x16cf,
            0x1000, // DSMAL: send buffer
            0x16cd,
            0x0300, // DSPA: start of Aux A L/R/S
            0x16c9,
            1, // DSCR: DSP to main memory
            0x16cb,
            0x0180, // DSB: send the three planes
            0x16cf,
            return_address, // DSMAL: return buffer
            0x16cd,
            0x0400, // DSPA: start of initially zero Main L/R/S
            0x16c9,
            0, // DSCR: return replaces zero Main planes
            0x16cb,
            0x0180, // DSB: read the three planes
            0x0021, // HALT
        ]);
        if return_address == 0x2000 {
            for offset in [0, 0x80, 0x100] {
                write_dsp_words(&mut m, u32::from(return_address) + offset, &[0, 8191]);
            }
        }
        start_loader(&mut m);
        upload(&mut m, &program, 0, 0);
        advance(&mut m, 4_000);
        assert_ne!(half(&mut m, 0x0a) & HALT, 0);
        let meta = snapshot_metadata(&mut m);
        let data = &meta["hardware"]["dsp_interface"]["core"]["dmem"];
        for plane in 0..3 {
            assert_eq!(read(&mut m, 0x1000 + plane * 0x80, 4), 8191);
            let head = 0x0400 + plane as usize * 64;
            assert_eq!(data[head], 0);
            assert_eq!(data[head + 1], 8191);
        }
    }
}

fn ax_voice(address: u16, next: u16, cursor: u16, route: u16, levels: [u16; 18]) -> [u16; 0x62] {
    let mut voice = [0; 0x62];
    voice[1] = next;
    voice[3] = address;
    voice[4] = 2; // Direct PCM, no rate conversion.
    voice[6] = route;
    voice[7] = 1;
    voice[8] = 1;
    voice[0x09..0x1b].copy_from_slice(&levels);
    voice[0x28] = 0xa000; // Zero slot updates in separate memory.
    voice[0x32] = 0x7fff;
    voice[0x38] = 0x000a;
    voice[0x3c] = 0x1fff;
    voice[0x3e] = cursor;
    voice[0x4f] = 0x0800;
    voice
}

fn ax_fixture_machine(upload_words: &[u16], digest: &str) -> Machine {
    ax_fixture_machine_mode(upload_words, digest, false)
}

fn ax_fixture_machine_mode(upload_words: &[u16], digest: &str, native: bool) -> Machine {
    let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
    if native {
        m.request_audio_hle();
    }
    start_loader(&mut m);
    upload(&mut m, upload_words, 0, 0x10);
    let meta = snapshot_metadata(&mut m);
    assert_eq!(
        meta["hardware"]["dsp_interface"]["uploads"][0]["sha256"],
        digest
    );
    advance(&mut m, 120);
    assert_eq!(receive(&mut m), 0xdcd1_0000);
    m
}

fn ax_source(m: &mut Machine, cursor: u16, words: &[u16; 160]) {
    write_dsp_words(m, 0x10000, words);
    start_aux(m, 0x10000, u32::from(cursor) * 2, 320);
    advance(m, 80);
}

fn run_ax_list(m: &mut Machine, commands: &[u16], list_bytes: u16) {
    assert!(commands.len() * 2 <= usize::from(list_bytes));
    let mut list = commands.to_vec();
    list.resize(usize::from(list_bytes) / 2, 0);
    write_dsp_words(m, 0x9000, &list);
    send(m, 0xbabe_0000 | u32::from(list_bytes));
    advance(m, 120);
    assert_eq!(half(m, 0) & 0x8000, 0);
    send(m, 0x9000);
    advance(m, 300_000);
    assert_eq!(receive(m), 0xdcd1_0002);
}

const AX_VOLUME_WORDS: [[u32; 3]; 3] = [[0x09, 0x0b, 0x17], [0x0d, 0x0f, 0x19], [0x11, 0x13, 0x15]];
const AX_LAST_WORDS: [[u32; 3]; 3] = [[0x29, 0x2c, 0x2f], [0x2a, 0x2d, 0x30], [0x2b, 0x2e, 0x31]];
const AX_VOICE_LIST: [u16; 7] = [0x00, 0, 0xb000, 0x02, 0, 0xa100, 0x03];

fn ax_isolated_voice(m: &mut Machine, selector: u16, main_volume: u16, steps: [u16; 9]) {
    let mut source = [0; 160];
    source[0] = 8192;
    source[159] = 8192;
    ax_source(m, 0x1000, &source);
    let mut levels = [0; 18];
    for (bus, volumes) in AX_VOLUME_WORDS.into_iter().enumerate() {
        for (channel, word) in volumes.into_iter().enumerate() {
            let offset = (word - 0x09) as usize;
            levels[offset..offset + 2].copy_from_slice(&[
                if bus == 0 { main_volume } else { 0x8000 },
                steps[bus * 3 + channel],
            ]);
        }
    }
    write_dsp_words(m, 0xa100, &ax_voice(0xa100, 0, 0x1000, selector, levels));
}

fn assert_ax_plane(m: &mut Machine, plane: u32, first: i32, last: i32, context: &str) {
    for sample in 0..160 {
        let expected = match sample {
            0 => first,
            159 => last,
            _ => 0,
        };
        let value = read(m, plane + sample * 4, 4) as i32;
        assert_eq!(
            value, expected,
            "{context}, plane {plane:#x}, sample {sample}"
        );
    }
}

fn check_ax_selector(
    mut m: Machine,
    list_bytes: u16,
    selector: u16,
    enabled: [u8; 3],
    ramped: [u8; 3],
    steps: [u16; 9],
) {
    ax_isolated_voice(&mut m, selector, 0x8000, steps);
    let mut commands = AX_VOICE_LIST.to_vec();
    commands.extend([
        0x04, 1, 0x3000, 1, 0x6000, // Aux A send and zero return.
        0x05, 1, 0x4000, 1, 0x7000, // Aux B send and zero return.
        0x06, 1, 0x2000, 0x0f, // Main export and end.
    ]);
    run_ax_list(&mut m, &commands, list_bytes);

    let context = format!("selector {selector:#06x}");
    for (bus, base) in [0x12000, 0x13000, 0x14000].into_iter().enumerate() {
        for channel in 0..3 {
            let has_signal = enabled[bus] & (1 << channel) != 0;
            let (first, last, final_volume) = if !has_signal {
                (0, 0, 0x8000)
            } else if ramped[bus] & (1 << channel) != 0 {
                (8191, 13278, 0xd000)
            } else {
                (8191, 8191, 0x8000)
            };
            assert_ax_plane(&mut m, base + channel as u32 * 0x280, first, last, &context);

            let volume = AX_VOLUME_WORDS[bus][channel];
            assert_eq!(
                read(&mut m, 0xa100 + volume * 2, 2),
                final_volume,
                "{context}"
            );
            assert_eq!(
                read(&mut m, 0xa100 + (volume + 1) * 2, 2),
                u32::from(steps[bus * 3 + channel]),
                "{context}"
            );
            let contribution = if selector == 0x3000 { 0 } else { last as u32 };
            assert_eq!(
                read(&mut m, 0xa100 + AX_LAST_WORDS[bus][channel] * 2, 2),
                contribution,
                "{context}"
            );
        }
    }
}

fn check_ax_return(
    mut m: Machine,
    list_bytes: u16,
    selector: u16,
    sends: [i32; 3],
    command: u16,
    shared: bool,
) {
    ax_isolated_voice(&mut m, selector, 0, [0; 9]);
    let return_address = if shared { 0x13000 } else { 0x16000 };
    let seeded = if command == 0x04 {
        [8191, 8191, 8191]
    } else {
        [1000, -2000, 3000]
    };
    if !shared {
        for (channel, sample) in seeded.into_iter().enumerate() {
            write_dsp_words(
                &mut m,
                return_address + channel as u32 * 0x280,
                &[(sample >> 16) as u16, sample as u16],
            );
        }
    }

    let mut commands = AX_VOICE_LIST.to_vec();
    commands.extend([
        command,
        1,
        0x3000,
        1,
        return_address as u16,
        0x06,
        1,
        0x2000,
        0x0f,
    ]);
    run_ax_list(&mut m, &commands, list_bytes);

    let context = format!("selector {selector:#06x}, aux command {command:#04x}, shared={shared}");
    for (channel, send) in sends.into_iter().enumerate() {
        let offset = channel as u32 * 0x280;
        assert_ax_plane(&mut m, 0x13000 + offset, send, send, &context);
        let (first, last) = if shared {
            (send, send)
        } else {
            (seeded[channel], 0)
        };
        assert_ax_plane(&mut m, 0x12000 + offset, first, last, &context);

        assert_eq!(
            read(&mut m, 0xa100 + AX_LAST_WORDS[0][channel] * 2, 2),
            0,
            "{context}"
        );
        for bus in &AX_LAST_WORDS[1..] {
            assert_eq!(
                read(&mut m, 0xa100 + bus[channel] * 2, 2),
                send as u32,
                "{context}"
            );
        }
    }
}

// The test program is supplied by the owner from the SHA-identified local discs.
// The test writes its own voice blocks, ARAM samples, lists and return buffers.
#[test]
#[ignore = "requires ALCHEMII_EARLY_AX and ALCHEMII_LATER_AX paths to local uploads"]
fn ax_reference_rom_list_fixtures() {
    for (variable, digest, list_bytes, ramp, constant) in [
        (
            "ALCHEMII_EARLY_AX",
            "be04d4ee80c858c79a5a140379095f13e86ae3a3a575a0a08683b1dcda4d1c77",
            0x180,
            0x0008,
            0x0000,
        ),
        (
            "ALCHEMII_LATER_AX",
            "ccfb81d9afa40688deff1a70e5da4bba1038a23713b4813a22ad900689a79e22",
            0x040,
            0x000b,
            0x0003,
        ),
    ] {
        let path = std::env::var_os(variable).expect("the local AX upload path is set");
        let bytes = std::fs::read(path).unwrap();
        let (words, remainder) = bytes.as_chunks::<2>();
        assert!(remainder.is_empty());
        let words: Vec<_> = words.iter().copied().map(u16::from_be_bytes).collect();
        let new_machine = || ax_fixture_machine(&words, digest);
        let mut m = new_machine();
        for (cursor, pattern) in [
            (0x1000, [8192_i16, -8192, 2048, -2048]),
            (0x1100, [4096, -4096, 1024, -1024]),
        ] {
            let words = std::array::from_fn(|i| pattern[i % 4] as u16);
            ax_source(&mut m, cursor, &words);
        }

        let mut levels = [0; 18];
        levels[..4].copy_from_slice(&[0xfffe, 2, 0x8000, (-3_i16) as u16]);
        write_dsp_words(
            &mut m,
            0xa100,
            &ax_voice(0xa100, 0xa200, 0x1000, ramp, levels),
        );
        levels[..4].copy_from_slice(&[0x4000, 99, 0, (-256_i16) as u16]);
        write_dsp_words(
            &mut m,
            0xa200,
            &ax_voice(0xa200, 0, 0x1100, constant, levels),
        );
        run_ax_list(
            &mut m,
            &[
                0x00, 0, 0xb000, // Clear all nine planes.
                0x02, 0, 0xa100, 0x03, // Render the two-voice list.
                0x06, 0x0001, 0x2000, // Export main.
                0x0e, 0x0001, 0x3000, 0x0001, 0x4000, 0x0f,
            ],
            list_bytes,
        );
        assert_eq!(read(&mut m, 0x12000, 4), 18428);
        assert_eq!(read(&mut m, 0x12280, 4), 8191);
        assert_eq!(read(&mut m, 0x14000, 2), 8191);
        assert_eq!(read(&mut m, 0x14002, 2), 18428);

        for (voice, parameters, last, cursor) in [
            (
                0xa100,
                [0x013e, 2, 0x7e20, -3_i16 as u16],
                [-20, -2019],
                0x10a0,
            ),
            (0xa200, [0x4000, 99, 0, -256_i16 as u16], [-512, 0], 0x11a0),
        ] {
            for (i, expected) in parameters.into_iter().enumerate() {
                assert_eq!(
                    read(&mut m, voice + (0x09 + i as u32) * 2, 2),
                    u32::from(expected)
                );
            }
            for (offset, expected) in [0x29, 0x2c].into_iter().zip(last) {
                assert_eq!(
                    read(&mut m, voice + offset * 2, 2),
                    u32::from(expected as u16)
                );
            }
            assert_eq!(read(&mut m, voice + 0x3d * 2, 4), cursor);
        }

        let early = list_bytes == 0x180;
        let constant_cases: &[(u16, [u8; 3])] = if early {
            &[
                (0x0007, [7, 7, 7]),
                (0x0010, [3, 0, 3]),
                (0x0011, [3, 7, 3]),
                (0x0017, [3, 0, 0]),
            ]
        } else {
            &[
                (0x0080, [0, 4, 0]),
                (0x1000, [0, 0, 4]),
                (0x16b7, [7, 7, 7]),
                (0x0777, [7, 3, 3]),
                (0x07f7, [7, 7, 3]),
                (0x1777, [7, 3, 7]),
                (0x3777, [7, 3, 7]),
            ]
        };
        for &(selector, enabled) in constant_cases {
            check_ax_selector(new_machine(), list_bytes, selector, enabled, [0; 3], [0; 9]);
        }

        if early {
            for (selector, ramped) in [(0x0007, [0; 3]), (0x000f, [7; 3])] {
                check_ax_selector(
                    new_machine(),
                    list_bytes,
                    selector,
                    [7; 3],
                    ramped,
                    [128; 9],
                );
            }
        } else {
            let surround_steps = [0, 0, 0, 0, 0, 128, 0, 0, 128];
            for (selector, enabled, ramped) in [
                (0x16b7, [7, 7, 7], [0, 0, 0]),
                (0x17b7, [7, 7, 7], [0, 4, 0]),
                (0x36b7, [7, 7, 7], [0, 0, 4]),
                (0x37b7, [7, 7, 7], [0, 4, 4]),
                (0x0777, [7, 3, 3], [0, 0, 0]),
                (0x2777, [7, 3, 3], [0, 0, 0]),
                (0x0180, [0, 4, 0], [0, 4, 0]),
                (0x3000, [0, 0, 4], [0, 0, 4]),
                (0x3200, [0, 0, 5], [0, 0, 4]),
                (0x3400, [0, 0, 6], [0, 0, 4]),
            ] {
                check_ax_selector(
                    new_machine(),
                    list_bytes,
                    selector,
                    enabled,
                    ramped,
                    surround_steps,
                );
            }
            for (selector, ramped) in [(0x16b7, [0; 3]), (0x1eff, [7, 3, 3])] {
                check_ax_selector(
                    new_machine(),
                    list_bytes,
                    selector,
                    [7; 3],
                    ramped,
                    [128; 9],
                );
            }
        }

        let return_cases: &[(u16, [i32; 3])] = if early {
            &[(0x0007, [8191; 3])]
        } else {
            &[(0x16b7, [8191; 3]), (0x0777, [8191, 8191, 0])]
        };
        for &(selector, sends) in return_cases {
            for command in [0x04, 0x05] {
                for shared in [false, true] {
                    check_ax_return(new_machine(), list_bytes, selector, sends, command, shared);
                }
            }
        }
    }
}

// Spec 05 sections 4 and 7: running DSP steps in batches up to the next step the CPU could see
// gives the same machine as servicing every step, with DSP interrupts, mail, DMA to main
// memory, decrementer interrupts and CPU acknowledgements interleaved.
#[test]
fn batched_dsp_steps_match_one_step_per_service() {
    const START: u16 = 0x20;
    const RFI: u32 = 0x4c00_0064;
    let mut program = vec![0; usize::from(START)];
    program.extend([
        0x11ff,
        START + 4, // BLOOPI #255 over the next three instructions
        0x7600,    // INC $ac0
        0x0503,    // ADDIS $ac1, #3
        0x7700,    // INC $ac1
        0x00fe,
        0x0000, // SR @0x0000, $ac0.m
        0x00ff,
        0x0001, // SR @0x0001, $ac1.m
        0x16fc,
        0x1234, // mail high
        0x16fd,
        0x5678, // mail low: send
        0x16ce,
        0x0000,
        0x16cf,
        0x1000, // main memory 0x1000
        0x16cd,
        0x0000, // DSP address 0
        0x16c9,
        0x0001, // to main memory
        0x16cb,
        0x0020, // DMA 32 bytes
        0x16fb,
        0x0001, // interrupt the CPU
        0x029f,
        START, // JMP START
    ]);
    let run = |batched: bool| {
        let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
        m.set_dsp_batching(batched);
        m.write_physical(0x500, &RFI.to_be_bytes()).unwrap();
        m.write_physical(0x900, &RFI.to_be_bytes()).unwrap();
        start_loader(&mut m);
        upload(&mut m, &program, 0, START);
        write(&mut m, PI + 4, 4, 0x40);
        set_half(&mut m, 0x0a, SELECT | 0x100);
        m.cpu.msr = MSR_EE;
        m.write_spr(22, 2_000).unwrap();
        let mut log = Vec::new();
        for i in 0..2_000_u64 {
            advance(&mut m, 397 + (i % 7) * 31);
            if i % 9 != 8 && read(&mut m, PI, 4) & 0x40 != 0 {
                set_half(&mut m, 0x0a, SELECT | 0x180);
            }
            while i % 5 != 4 && receiving(&mut m) {
                log.push(u64::from(receive(&mut m)));
            }
            if i % 200 == 0 {
                m.write_spr(22, 900 + i as u32).unwrap();
            }
            log.push(m.time);
            log.push(m.last_exception.map_or(0, |record| record.time));
        }
        let metadata = snapshot_metadata(&mut m);
        let dsp = &metadata["hardware"]["dsp_interface"];
        (
            log,
            m.cpu.clone(),
            m.ram(0x1000, 32).unwrap().to_vec(),
            dsp["execution"].clone(),
            dsp["core"].clone(),
        )
    };
    let batched = run(true);
    let stepped = run(false);
    let execution = &batched.3;
    assert!(execution["instructions"].as_u64().unwrap() > 50_000);
    assert!(execution["dsp_interrupts_sent"].as_u64().unwrap() > 20);
    assert!(batched.2.iter().any(|&byte| byte != 0));
    assert!(batched == stepped);
}

// The two scheduler modes serialize different processor deadlines and event IDs. Compare
// the complete DSP snapshot payload, including the execution fields used by the run report.
fn recurring_dsp_pair(program: &[u16], start: u16) -> [(Machine, Capture); 2] {
    [true, false].map(|batched| dsp_scheduler_machine(program, start, batched))
}

fn dsp_scheduler_machine(program: &[u16], start: u16, batched: bool) -> (Machine, Capture) {
    let host = Capture::default();
    let mut m = machine(1_000_000, Profile::GameCube, host.clone(), false);
    m.set_dsp_batching(batched);
    // Keep the decrementer from clamping every DSP deadline to one slot.
    m.write_spr(22, 0x7fff_ffff).unwrap();
    start_loader(&mut m);
    upload(&mut m, program, 0, start);
    write(&mut m, PI + 4, 4, 0x40);
    set_half(&mut m, 0x0a, SELECT | 0x100);
    (m, host)
}

fn compare_recurring_dsp(machines: &mut [(Machine, Capture); 2]) -> serde_json::Value {
    let [(batched, batch_host), (stepped, step_host)] = machines;
    let dsp = |m: &mut Machine| snapshot_metadata(m)["hardware"]["dsp_interface"].clone();
    let snapshot = dsp(batched);
    assert_eq!(snapshot, dsp(stepped));
    assert!(batched.cpu == stepped.cpu);
    assert_eq!(batched.time, stepped.time);
    assert_eq!(*batch_host.audio.borrow(), *step_host.audio.borrow());
    assert_eq!(*batch_host.log.borrow(), *step_host.log.borrow());
    assert_eq!(snapshot["execution"]["skipped"], 0);
    assert!(snapshot["wait_period"].is_null());
    snapshot
}

#[test]
fn recurring_cpu_mail_high_loop_wakes_on_partial_and_full_mail_writes() {
    for (mask, send_full_mail) in [(0x1000, false), (0x8000, true)] {
        let program = [
            0x0080, 0x2345, // prefix: LRI $ar0, #0x2345
            0x02bf, 0x000b, // CALL read_mail
            0x029c, 0x0002, // JLN back if high bit not set
            0x00d8, 0xffff, // LR $ax0.l, CMBL
            0x00f8, 0xfffd, // SR DMBL, $ax0.l
            0x0021, // HALT
            0x00de, 0xfffe, // read_mail: LR $ac0.m, CMBH
            0x02c0, mask,   // ANDCF $ac0.m, #mask
            0x02df, // RET
        ];
        let mut pair = recurring_dsp_pair(&program, 0);
        for (m, _) in &mut pair {
            set_half(m, 0x36, 0x8001); // periodic audio DMA through the wait
            advance(m, 100_013);
        }
        let snapshot = compare_recurring_dsp(&mut pair);
        assert!(snapshot["execution"]["instructions"].as_u64().unwrap() > 16_000);

        for (m, _) in &mut pair {
            let before = m.time;
            if send_full_mail {
                send(m, 0x1000_5678);
            } else {
                set_half(m, 0, 0x1000);
            }
            assert_eq!(m.time, before);
            advance(m, 61);
            assert_eq!(
                receive(m),
                if send_full_mail {
                    0x8000_5678
                } else {
                    0x8000_0000
                }
            );
            assert_eq!(half(m, 0x0a) & HALT, HALT);
        }
        compare_recurring_dsp(&mut pair);
    }
}

#[test]
fn recurring_dsp_mail_high_loop_wakes_when_cpu_consumes_mail() {
    let program = [
        0x16fc, 0x1234, // send first mail
        0x16fd, 0x5678, 0x02bf, 0x000b, // CALL read_mail
        0x029d, 0x0004, // JL back while DMBH is pending
        0x16fd, 0x9abc, // send second mail
        0x0021, // HALT
        0x00de, 0xfffc, // read_mail: LR $ac0.m, DMBH
        0x02c0, 0x8000, 0x02df, // RET
    ];
    let mut pair = recurring_dsp_pair(&program, 0);
    for (m, _) in &mut pair {
        advance(m, 100_019);
        assert_eq!(half(m, 4), 0x9234);
        assert_eq!(read(m, DSP + 6, 1), 0x56);
        advance(m, 16_009);
    }
    let snapshot = compare_recurring_dsp(&mut pair);
    assert_eq!(snapshot["execution"]["dsp_mail_sent"], 2); // greeting and first mail
    for (m, _) in &mut pair {
        assert_eq!(receive(m), 0x9234_5678);
        advance(m, 61);
        assert_eq!(receive(m), 0x9234_9abc);
    }
    compare_recurring_dsp(&mut pair);
}

#[test]
fn recurring_dmem_loop_restores_temporary_writes_and_wakes_on_dsp_irq() {
    const START: u16 = 0x20;
    let mut program = vec![0; usize::from(START)];
    program[14..19].copy_from_slice(&[
        0x009e, 1, // LRI $ac0.m, #1
        0x00fe, 0x0040, // SR @0x0040, $ac0.m
        0x02ff, // RTI
    ]);
    program.extend([
        0x1305, // EIE
        0x0098,
        0x1234, // LRI $ax0.l, #0x1234
        0x00f8,
        0x0041, // SR @0x0041, $ax0.l
        0x0099,
        0x5678, // LRI $ax1.l, #0x5678
        0x00f9,
        0x0041, // temporarily replace @0x0041
        0x00f8,
        0x0041, // restore @0x0041
        0x00de,
        0x0040, // LR $ac0.m, @0x0040
        0x02c0,
        1, // ANDCF $ac0.m, #1
        0x029c,
        START + 7,
        0x16fd,
        0xabcd,
        0x0021,
    ]);
    let mut pair = recurring_dsp_pair(&program, START);
    for (m, _) in &mut pair {
        // End between DSP slots with the temporary word still in memory.
        advance(m, 100_024);
    }
    let snapshot = compare_recurring_dsp(&mut pair);
    assert_eq!(snapshot["core"]["dmem"][0x41], 0x5678);
    let state = pair[0].0.save_state().unwrap();
    let mut restored = machine(1_000_000, Profile::GameCube, Capture::default(), false);
    restored.restore_state(&state).unwrap();
    assert!(restored.save_state().unwrap() == state);

    for m in [&mut pair[0].0, &mut restored] {
        set_half(m, 0x0a, SELECT | 0x102);
        advance(m, 91);
        assert_eq!(receive(m), 0x8000_abcd);
    }
    set_half(&mut pair[1].0, 0x0a, SELECT | 0x102);
    advance(&mut pair[1].0, 91);
    assert_eq!(receive(&mut pair[1].0), 0x8000_abcd);
    let woke = compare_recurring_dsp(&mut pair);
    assert_eq!(woke["execution"]["cpu_interrupts_taken"], 1);
    assert_eq!(woke["core"]["dmem"][0x41], 0x1234);
    assert!(pair[0].0.save_state().unwrap() == restored.save_state().unwrap());
}

#[test]
fn instruction_dma_refreshes_cached_opcodes_and_operands_after_restore() {
    let mut pair = recurring_dsp_pair(
        &[
            0x0098, 0x1111, // LRI AX0L, before DMA changes its operand
            0x16c9, 2, // DSCR: main memory to IMEM
            0x16cd, 1, // DSPA: replace the operand and following opcode
            0x16ce, 0, // DSMAH
            0x16cf, 0x9000, // DSMAL
            0x16cb, 4, // DSB: start DMA
            0x029f, 0, // JMP back to LRI, then execute the new HALT
        ],
        0,
    );
    for (m, _) in &mut pair {
        m.write_physical(0x9000, &[0xab, 0xcd, 0x00, 0x21]).unwrap();
        advance(m, 12);
    }
    let before = compare_recurring_dsp(&mut pair);
    assert_eq!(before["core"]["regs"]["ax_l"][0], 0x1111);
    assert_eq!(before["core"]["imem"][1], 0x1111);
    assert_eq!(before["core"]["imem"][2], 0x16c9);
    let state = pair[0].0.save_state().unwrap();
    let mut restored = machine(1_000_000, Profile::GameCube, Capture::default(), false);
    restored.restore_state(&state).unwrap();

    let [(batched, _), (stepped, _)] = &mut pair;
    for m in [batched, stepped, &mut restored] {
        advance(m, 100);
        assert_eq!(half(m, 0x0a), SELECT | HALT | 0x100);
    }
    let after = compare_recurring_dsp(&mut pair);
    assert_eq!(after["core"]["regs"]["ax_l"][0], 0xabcd);
    assert_eq!(after["core"]["imem"][1], 0xabcd);
    assert_eq!(after["core"]["imem"][2], 0x0021);
    assert_eq!(
        after,
        snapshot_metadata(&mut restored)["hardware"]["dsp_interface"]
    );
}

#[test]
fn batched_dsp_adopts_stored_register_writes_across_a_rewind() {
    let mut program = vec![
        0x16ef, 0x1234, // initialize the stored ARAM DMA mask
        0x16c9, 0x0007, // DSCR masks out bit 2
    ];
    program.extend([0; 32]); // place the writes below after a rewind checkpoint
    program.extend([
        0x16ef, 0xabcd, // overwrite the stored mask
        0x16ee, 0x0000, // create an entry with an explicit zero
        0x00d8, 0xffef, // load the new mask through the overlay
        0x00f8, 0x0040, // save it in DMEM
        0x00f8, 0xfffd, // stop the trial at the visible mailbox write
        0x0021, // HALT
    ]);

    let mut pair = recurring_dsp_pair(&program, 0);
    for (m, _) in &mut pair {
        advance(m, 500);
        assert_eq!(receive(m), 0x8000_abcd);
    }
    let snapshot = compare_recurring_dsp(&mut pair);
    assert_eq!(snapshot["registers"]["dma_control"], 3);
    assert_eq!(snapshot["registers"]["stored"]["65518"], 0);
    assert_eq!(snapshot["registers"]["stored"]["65519"], 0xabcd);
    assert_eq!(snapshot["core"]["dmem"][0x40], 0xabcd);
}

#[test]
fn batched_dsp_adopts_accelerator_registers_on_both_consoles() {
    for profile in [Profile::GameCube, Profile::Wii] {
        let mut program = vec![0x16dc, 0x1111]; // write YN2 before the rewind checkpoint
        program.extend([0; 250]);
        program.extend([
            0x16dc, 0x2345, // overwrite YN2 after the checkpoint
            0x00d8, 0xffdc, // read YN2 back
            0x00f8, 0x0040, // store it in DMEM
            0x00f8, 0xfffd, // publish it at the horizon
            0x0021, // HALT
        ]);
        let make = |batched| {
            let mut m = machine(1_000_000, profile, Capture::default(), false);
            m.set_dsp_batching(batched);
            m.write_spr(22, 0x7fff_ffff).unwrap();
            start_loader(&mut m);
            upload(&mut m, &program, 0, 0);
            write(&mut m, PI + 4, 4, 0x40);
            set_half(&mut m, 0x0a, SELECT | 0x100);
            advance(&mut m, 1_600);
            assert_eq!(receive(&mut m), 0x8000_2345);
            snapshot_metadata(&mut m)["hardware"]["dsp_interface"].clone()
        };
        let batched = make(true);
        assert_eq!(batched, make(false));
        assert_eq!(batched["registers"]["accelerator"]["yn2"], 0x2345);
        assert_eq!(batched["core"]["dmem"][0x40], 0x2345);
    }
}

#[test]
fn pending_dsp_trial_rolls_back_for_an_early_sync_and_for_save() {
    let mut program = vec![
        0x0098, 0x4567, // load AX0L
        0x00f8, 0x0040, // make a DMEM write before the interruption
        0x16df, 0x1234, // write ACIN
    ];
    program.extend([0; 40]);
    program.extend([
        0x00f8, 0x0041, // make a later DMEM write within the trial
        0x16df, 0x5678, // overwrite ACIN within the trial
        0x00f8, 0xfffd, // send mail at the horizon
        0x0021, // HALT
    ]);

    for interrupt_with_mmio in [false, true] {
        let mut pair = recurring_dsp_pair(&program, 0);
        for (m, _) in &mut pair {
            advance(m, 23);
            if interrupt_with_mmio {
                assert!(!receiving(m));
            }
        }
        let saved = pair[0].0.save_state().unwrap();
        let before = compare_recurring_dsp(&mut pair);
        assert_eq!(before["core"]["dmem"][0x40], 0x4567);
        assert_eq!(before["core"]["dmem"][0x41], 0);
        assert_eq!(before["registers"]["accelerator"]["acin"], 0x1234);

        let mut restored = machine(1_000_000, Profile::GameCube, Capture::default(), false);
        restored.restore_state(&saved).unwrap();
        let [(batched, _), (stepped, _)] = &mut pair;
        for m in [&mut restored, batched, stepped] {
            advance(m, 500);
            assert_eq!(receive(m), 0x8000_4567);
        }
        let after = compare_recurring_dsp(&mut pair);
        assert_eq!(after["core"]["dmem"][0x41], 0x4567);
        assert_eq!(after["registers"]["accelerator"]["acin"], 0x5678);
        assert_eq!(
            after,
            snapshot_metadata(&mut restored)["hardware"]["dsp_interface"]
        );
    }
}

#[test]
fn adaptive_horizons_match_stepwise_execution_during_access_bursts_and_idle() {
    let program = [
        0x1108, 8, // outer BLOOPI #8
        0x11ff, 7, // inner BLOOPI #255
        0x7600, 0x7600, 0x7600, 0x7600, // INC $ac0
        0,      // outer loop end
        0x02bf, 13, 0x029f, 9, 0x02df, // CALL, JMP, RET
    ];
    let mut pair = recurring_dsp_pair(&program, 0);
    for (m, _) in &mut pair {
        m.write_physical(0x2000, &[0x12; 32]).unwrap();
        write(m, DSP + 0x30, 4, 0x2000);
        set_half(m, 0x36, 0x8001);
        for access in 0..48 {
            advance(m, 13 + access % 7);
            set_half(m, 0, access as u32);
            assert!(!receiving(m));
        }
    }
    let active = compare_recurring_dsp(&mut pair);
    assert!(active["core"]["regs"]["ac"][0].as_u64().unwrap() < 8160);

    let saved = pair[0].0.save_state().unwrap();
    let capture = Capture::default();
    let mut restored = machine(1_000_000, Profile::GameCube, capture.clone(), false);
    restored.restore_state(&saved).unwrap();
    let first_audio = pair[0].1.audio.borrow().len();
    for m in [&mut pair[0].0, &mut restored] {
        advance(m, 50_013);
        assert!(!receiving(m));
    }
    advance(&mut pair[1].0, 50_013);
    assert!(!receiving(&mut pair[1].0));
    let idle = compare_recurring_dsp(&mut pair);
    assert_eq!(idle["core"]["regs"]["ac"][0], 8160);
    assert_eq!(
        idle,
        snapshot_metadata(&mut restored)["hardware"]["dsp_interface"]
    );
    assert!(pair[0].1.audio.borrow().len() > first_audio);
    assert_eq!(
        pair[0].1.audio.borrow()[first_audio..],
        *capture.audio.borrow()
    );
}

#[test]
fn dry_stop_marks_match_stepwise_ifx_poll_irq_halt_and_rom() {
    const START: u16 = 0x20;
    for stop_in_rom in [false, true] {
        let mut program = vec![0; usize::from(START)];
        program[14..19].copy_from_slice(&[
            0x0099, 0x9876, // interrupt vector: LRI $ax1.l, #0x9876
            0x00f9, 0x0041, // SR @0x0041, $ax1.l
            0x02ff, // RTI
        ]);
        program.extend([
            0x1305, // EIE
            0x0080,
            0xffff, // LRI $ar0, #CMBL
            0x0083,
            0x0040, // LRI $ar3, #0x0040
            0x009e,
            0x1234, // LRI $ac0.m, #0x1234
            0x8900, // wait: CLR $ac1
            0x27fe, // LRS $ac1.m, CMBH
            0x03c0,
            0x8000, // ANDCF $ac1.m, #pending
            0x029c,
            START + 7, // JLN wait
            0x8080,    // NX + 'LS: load CMBL into AX0L and store AC0M to DMEM
            0x00f8,
            0xfffd, // SR DMBL, $ax0.l
            0x16fb,
            1, // signal CPU IRQ
        ]);
        if stop_in_rom {
            program.extend([0x02bf, 0x8ff0]); // CALL to an unavailable ROM entry
        } else {
            program.push(0x0021); // HALT
        }
        let mut pair = recurring_dsp_pair(&program, START);
        for (m, _) in &mut pair {
            advance(m, 700);
            assert_eq!(
                snapshot_metadata(m)["hardware"]["dsp_interface"]["wait_period"],
                4
            );
            set_half(m, 0x0a, SELECT | 0x102);
            send(m, 0x0000_5678);
            advance(m, 500);
            assert_eq!(receive(m), 0x8000_5678);
            assert_eq!(read(m, PI, 4) & 0x40, 0x40);
            assert_eq!(half(m, 0x0a) & HALT, if stop_in_rom { 0 } else { HALT });
        }
        let snapshot = compare_recurring_dsp(&mut pair);
        assert_eq!(snapshot["core"]["dmem"][0x40], 0x1234);
        assert_eq!(snapshot["core"]["dmem"][0x41], 0x9876);
        assert_eq!(snapshot["execution"]["cpu_interrupts_taken"], 1);
        if stop_in_rom {
            assert_eq!(snapshot["execution"]["missing_irom"]["36848"], 1);
        }
    }
}

#[test]
fn dsp_recurrence_cannot_skip_a_register_write_that_changes_accelerator_state() {
    // The core and its DMEM return to their initial state on the first loop iteration.
    let mut pair = recurring_dsp_pair(&[0x16de, 0xabcd, 0x029f, 0], 0);
    for (m, _) in &mut pair {
        advance(m, 50_021);
    }
    let dsp = compare_recurring_dsp(&mut pair);
    assert_eq!(dsp["registers"]["accelerator"]["gain"], 0xabcd);
    assert!(dsp["execution"]["instructions"].as_u64().unwrap() > 8_000);
}

#[cfg(all(feature = "desktop", not(target_arch = "wasm32")))]
#[test]
fn fast_dsp_shortens_quanta_during_serial_mailbox_traffic() {
    use alchemii_runtime::desktop::{attach_fast_dsp, finish_fast_dsp};

    const NOMINAL: u64 = 498;
    const SHORT: u64 = 96;
    let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
    attach_fast_dsp(&mut m, 0.5).unwrap();
    start_loader(&mut m);
    upload(
        &mut m,
        &[
            0x00de, 0xfffe, // read CMBH
            0x02c0, 0x8000, // test pending
            0x029c, 0, // loop while there is no CPU request
            0x00d8, 0xffff, // take the request
            0x00f8, 0xfffd, // echo it
            0x16fb, 1, // raise the DSP IRQ
            0x029f, 0, // wait for the next request
        ],
        0,
        0,
    );

    let exchange = |m: &mut Machine, mail, reply_cycles| {
        send(m, mail);
        assert_eq!(half(m, 0) & 0x8000, 0x8000);
        advance(m, NOMINAL);
        assert!(!receiving(m));
        assert_eq!(half(m, 0x0a) & 0x80, 0);
        advance(m, reply_cycles - 1);
        assert!(!receiving(m));
        assert_eq!(half(m, 0x0a) & 0x80, 0);
        advance(m, 1);
        assert_eq!(half(m, 0x0a) & 0x80, 0x80);
        assert_eq!(receive(m), 0x8000_0000 | mail);
        assert!(!receiving(m));
        assert_eq!(half(m, 0) & 0x8000, 0);
        set_half(m, 0x0a, SELECT | 0x80);
        assert_eq!(half(m, 0x0a) & 0x80, 0);
    };
    exchange(&mut m, 1, NOMINAL);
    exchange(&mut m, 2, NOMINAL);
    exchange(&mut m, 3, SHORT);
    // A four-quantum pause between request groups still uses the short cadence.
    advance(&mut m, 4 * NOMINAL / SHORT * SHORT);
    send(&mut m, 4);
    advance(&mut m, SHORT);
    assert!(!receiving(&mut m));
    advance(&mut m, SHORT);
    assert_eq!(receive(&mut m), 0x8000_0004);
    set_half(&mut m, 0x0a, SELECT | 0x80);

    // A longer pause expires the burst and restores the nominal cadence.
    advance(&mut m, 16 * NOMINAL / SHORT * SHORT);
    exchange(&mut m, 5, NOMINAL);
    finish_fast_dsp(&mut m).unwrap();
}

#[test]
fn changing_dsp_state_is_never_skipped() {
    let cases: &[&[u16]] = &[
        &[0x7600, 0x029f, 0], // increment $ac0
        &[
            0x00de, 0x0040, // LR $ac0.m, @0x0040
            0x7400, // INCM $ac0
            0x00fe, 0x0040, // SR @0x0040, $ac0.m
            0x8100, // CLR $ac0, leaving the difference only in DMEM
            0x029f, 0,
        ],
        &[
            0x16d7, 0xffff, // accelerator end address
            0x00d8, 0xffd3, // LR $ax0.l, accelerator raw data, advances its address
            0x029f, 2,
        ],
    ];
    for (i, program) in cases.iter().enumerate() {
        let mut pair = recurring_dsp_pair(program, 0);
        for (m, _) in &mut pair {
            advance(m, 50_021);
        }
        let dsp = compare_recurring_dsp(&mut pair);
        assert!(dsp["execution"]["instructions"].as_u64().unwrap() > 8_000);
        let changed = match i {
            0 => &dsp["core"]["regs"]["ac"][0],
            1 => &dsp["core"]["dmem"][0x40],
            _ => &dsp["registers"]["accelerator"]["current"],
        };
        assert!(changed.as_u64().unwrap() > 1_000);
    }
}
#[test]
#[ignore = "local early AX upload; full-state and late delay comparison"]
fn qualify_relaxed_ax_handoff() {
    let dir = std::path::PathBuf::from(std::env::var_os("ALCHEMII_AX_HANDOFF_DIR").unwrap());
    let upload = std::fs::read(std::env::var_os("ALCHEMII_EARLY_AX").unwrap()).unwrap();
    let words: Vec<_> = upload
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .collect();
    for variant in [
        "exact",
        "plain",
        "delay",
        "reference",
        "restored",
        "unsaved-switch",
        "unsaved-delay",
        "midlist-restored",
    ] {
        eprintln!("AXCASE {variant}");
        let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
        if matches!(
            variant,
            "plain"
                | "delay"
                | "restored"
                | "unsaved-switch"
                | "unsaved-delay"
                | "midlist-restored"
        ) {
            m.request_audio_hle();
        }
        start_qualified_ax_list(&mut m, &words);
        for n in 0..7 {
            eprintln!("AXLIST {variant} {} {}", n + 1, m.time);
            if n != 0 {
                if n == 3 {
                    assert!(receiving(&mut m));
                    assert_eq!(receive(&mut m), 0xdcd10002);
                }
                send(&mut m, 0xcdd10003);
                advance(&mut m, 120);
            }
            send(&mut m, 0xbabe0180);
            advance(&mut m, 120);
            send(&mut m, 0x9000);
            if n == 3 {
                advance(&mut m, 54270);
                let _ = half(&mut m, 0x0a);
                if variant == "midlist-restored" {
                    let state = m.save_state().unwrap();
                    let mut fresh =
                        machine(1_000_000, Profile::GameCube, Capture::default(), false);
                    // The destination selects strict audio independently of the snapshot.
                    // Section 4.1.1 tests the fallback with audio enabled throughout.
                    fresh.request_audio_hle();
                    fresh.restore_state(&state).unwrap();
                    m = fresh;
                }
                write(
                    &mut m,
                    0xa300 + 2 * 0x1b,
                    2,
                    u32::from(matches!(
                        variant,
                        "delay" | "restored" | "unsaved-delay" | "midlist-restored"
                    )),
                );
                advance(&mut m, 300000 - 54270);
            } else {
                advance(&mut m, 300000);
            }
            assert!(receiving(&mut m));
            if n != 2 {
                assert_eq!(receive(&mut m), 0xdcd10002);
            }
            if n == 3 && variant == "reference" {
                write(&mut m, 0xa300 + 2 * 0x1b, 2, 1);
            }
            if matches!(n, 2 | 3) && variant == "restored" {
                let saved = m.save_state().unwrap();
                let mut fresh = machine(1_000_000, Profile::GameCube, Capture::default(), false);
                fresh.request_audio_hle();
                fresh.restore_state(&saved).unwrap();
                m = fresh;
            }
            if variant == "unsaved-switch"
                || matches!(variant, "unsaved-delay" | "midlist-restored") && n < 3
            {
                continue;
            }
            let state = m.save_state().unwrap();
            let len = u32::from_be_bytes(state[8..12].try_into().unwrap()) as usize;
            let mut meta: serde_json::Value = serde_json::from_slice(&state[12..12 + len]).unwrap();
            let obj = meta["hardware"]["dsp_interface"].as_object_mut().unwrap();
            let selection = &obj["uploads"][0]["audio_hle"];
            let handoff = serde_json::json!([
                selection["fallback_reason"],
                selection["fallback_phase"],
                selection["fallback_cycle"],
                selection["voices_rendered_without_delay"]
            ]);
            obj.remove("audio_hle");
            for up in obj.get_mut("uploads").unwrap().as_array_mut().unwrap() {
                up.as_object_mut().unwrap().remove("audio_hle");
            }
            let case = dir.join(format!("{variant}-{}", n + 1));
            std::fs::create_dir_all(&case).unwrap();
            std::fs::write(case.join("state.json"), serde_json::to_vec(&meta).unwrap()).unwrap();
            std::fs::write(
                case.join("handoff.json"),
                serde_json::to_vec(&handoff).unwrap(),
            )
            .unwrap();
            use sha2::{Digest, Sha256};
            std::fs::write(
                case.join("memory.sha256"),
                Sha256::digest(&state[12 + len..]).as_slice(),
            )
            .unwrap();
            for (name, addr, len) in [
                ("voice", 0xa300, 192),
                ("delay", 0xc000, 64),
                ("pcm", 0x14000, 640),
            ] {
                std::fs::write(case.join(name), m.ram(addr, len).unwrap()).unwrap();
            }
        }
        if matches!(variant, "exact" | "plain" | "unsaved-switch") {
            let prior = if variant == "unsaved-switch" {
                let v: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(dir.join("exact-7/state.json")).unwrap())
                        .unwrap();
                v["hardware"]["dsp_interface"]["core"]["dmem"][1]
                    .as_u64()
                    .unwrap()
            } else {
                snapshot_metadata(&mut m)["hardware"]["dsp_interface"]["core"]["dmem"][1]
                    .as_u64()
                    .unwrap()
            };
            write_dsp_words(
                &mut m,
                0x17000,
                &[0x16fc, 0x1234, 0x00c0, 1, 0x00e0, 0xfffd, 0x0021, 0],
            );
            send(&mut m, 0xcdd10001);
            advance(&mut m, 1000);
            for (i, w) in [0, 0, 0, 0x17000, 16, 0x0200, 0x0200, 0, 0, 0]
                .into_iter()
                .enumerate()
            {
                send(&mut m, w);
                advance(&mut m, 1000);
                let consumed = half(&mut m, 0) & 0x8000 == 0;
                eprintln!("SWITCHWORD {variant} {i} {consumed}");
            }
            advance(&mut m, 2000);
            let mdata = snapshot_metadata(&mut m);
            let dsp = &mdata["hardware"]["dsp_interface"];
            assert_eq!(dsp["uploads"].as_array().unwrap().len(), 2);
            assert_eq!(dsp["from_dsp"][0], 0x1234_0000 | prior);
            eprintln!(
                "SWITCH {variant} {:?} {:?} {:?} {:?} expect {prior:x}",
                dsp["core"]["pc"],
                dsp["core"]["regs"]["ar"],
                dsp["uploads"].as_array().unwrap().len(),
                dsp["from_dsp"]
            );
            std::fs::write(
                dir.join(format!("switch-{variant}.json")),
                serde_json::to_vec(&mdata).unwrap(),
            )
            .unwrap();
        }
    }
    for n in 1..=7 {
        let state = |v: &str| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(dir.join(format!("{v}-{n}/state.json"))).unwrap())
                .unwrap()
        };
        let compare = |a: &str, b: &str| {
            let (a, b) = (state(a), state(b));
            for key in [
                "core",
                "registers",
                "control",
                "from_dsp",
                "to_dsp",
                "next_step",
                "audio",
                "aux_regs",
                "wait_period",
            ] {
                assert_eq!(
                    a["hardware"]["dsp_interface"][key], b["hardware"]["dsp_interface"][key],
                    "list {n} field {key}"
                );
            }
        };
        compare("plain", "exact");
        if n >= 4 {
            for variant in ["delay", "restored", "unsaved-delay", "midlist-restored"] {
                compare(variant, "reference");
                for name in ["memory.sha256", "voice", "delay", "pcm"] {
                    let f = |v: &str| std::fs::read(dir.join(format!("{v}-{n}/{name}"))).unwrap();
                    assert_eq!(f(variant), f("reference"), "list {n} {name}");
                }
                let handoff: serde_json::Value = serde_json::from_slice(
                    &std::fs::read(dir.join(format!("{variant}-{n}/handoff.json"))).unwrap(),
                )
                .unwrap();
                assert_eq!(
                    handoff,
                    serde_json::json!(["initial time delay", "during_list", 1046226, 1])
                );
            }
        }
    }
}

fn start_qualified_ax_list(m: &mut Machine, words: &[u16]) {
    start_loader(m);
    upload_from(m, words, 0x80008000, 0, 0x10);
    advance(m, 120);
    assert_eq!(receive(m), 0xdcd10000);
    let samples = std::array::from_fn(|i| ((i as i32 - 80) * 213) as u16);
    ax_source(m, 0x1000, &samples);
    let mut levels = [0; 18];
    levels[0] = 0x8000;
    levels[2] = 0x6000;
    for (addr, next) in [(0xa100, 0xa300), (0xa300, 0)] {
        let mut v = ax_voice(addr, next, 0x1000, 0, levels);
        v[4] = 0;
        v[8] = 0;
        v[0x53] = 1;
        v[0x37] = 1;
        v[0x3a] = 0x1000;
        v[0x3c] = 0x109f;
        v[0x1d] = 0xc000;
        v[0x1f] = 8;
        v[0x21] = 8;
        write_dsp_words(m, u32::from(addr), &v[..96]);
    }
    let mut cmd = AX_VOICE_LIST.to_vec();
    cmd.extend([
        4, 2, 0x0000, 2, 0x1000, 5, 2, 0x2000, 2, 0x3000, 6, 1, 0x2000, 0x11, 2, 0x4000, 9, 1,
        0x2000, 0xe, 1, 0x3000, 1, 0x4000, 0xf,
    ]);
    cmd.resize(0xc0, 0);
    write_dsp_words(m, 0x9000, &cmd);
}

#[test]
#[ignore = "requires the locally identified early AX program"]
fn early_ax_unsupported_shapes_and_reset_handoff() {
    let upload = std::fs::read(std::env::var_os("ALCHEMII_EARLY_AX").unwrap()).unwrap();
    let words: Vec<_> = upload
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .collect();
    for (case, reason) in [
        ("delay", "initial time delay"),
        ("command", "command layout"),
        ("pointer", "bad pointer"),
        ("converter", "voice"),
        ("format", "voice"),
        ("selector", "voice"),
        ("count", "seed count"),
        ("overlap", "auxiliary transfer during list"),
        ("reset", "CPU interface"),
        ("held", "undrained completion"),
        ("reordered", "mail half order"),
        ("mail-before-dma", "mail during list DMA"),
    ] {
        eprintln!("AXBOUNDARY {case}");
        let run = |native| {
            let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
            if native {
                m.request_audio_hle();
            }
            start_qualified_ax_list(&mut m, &words);
            send(&mut m, 0xbabe0180);
            advance(&mut m, 120);
            send(&mut m, 0x9000);
            if case == "overlap" {
                advance(&mut m, 22500);
                write_dsp_words(&mut m, 0x16000, &[0x5237; 32]);
                start_aux(&mut m, 0x16000, 0x2100, 64);
                advance(&mut m, 300000);
                assert_eq!(receive(&mut m), 0xdcd10002);
            } else if case == "reset" {
                advance(&mut m, 50000);
                set_half(&mut m, 0x0a, SELECT | 1);
                advance(&mut m, 21);
            } else {
                advance(&mut m, 300000);
                if case != "held" {
                    assert_eq!(receive(&mut m), 0xdcd10002);
                }
                match case {
                    "delay" => write(&mut m, 0xa100 + 0x1b * 2, 2, 1),
                    "command" => write(&mut m, 0x9000, 2, 7),
                    "pointer" => write(&mut m, 0x9002, 4, 0x1fff_fffc),
                    "converter" => write(&mut m, 0xa100 + 4 * 2, 2, 2),
                    "format" => write(&mut m, 0xa100 + 0x38 * 2, 2, 0x19),
                    "selector" => write(&mut m, 0xa100 + 6 * 2, 2, 0x10),
                    "count" => write(&mut m, 0xb000, 2, 1),
                    _ => {}
                }
                if case == "reordered" {
                    set_half(&mut m, 2, 3);
                    set_half(&mut m, 0, 0xcdd1);
                } else {
                    send(&mut m, 0xcdd10003);
                }
                advance(&mut m, 120);
                send(&mut m, 0xbabe0180);
                advance(&mut m, 120);
                send(&mut m, 0x9000);
                if case == "mail-before-dma" {
                    let deadline = m.time + 120;
                    while half(&mut m, 0) & 0x8000 != 0 {
                        assert!(m.time < deadline);
                        advance(&mut m, 1);
                    }
                    send(&mut m, 0xbabe0000);
                }
                if case == "held" {
                    advance(&mut m, 300000);
                    let pending = receiving(&mut m);
                    let first = receive(&mut m);
                    advance(&mut m, 60);
                    eprintln!("AXHELD {native} {pending} {first:x} {}", receiving(&mut m));
                }
            }
            if !matches!(case, "held" | "reset") {
                advance(&mut m, 42);
            }
            let _ = half(&mut m, 0);
            if case == "overlap" {
                let capture =
                    std::path::PathBuf::from(std::env::var_os("ALCHEMII_AX_HANDOFF_DIR").unwrap());
                for (label, addr, size) in [
                    ("voice-a", 0xa100, 192),
                    ("voice-b", 0xa300, 192),
                    ("pcm", 0x14000, 640),
                    ("planes", 0x12000, 1920),
                ] {
                    let path = capture.join(format!("overlap-{label}"));
                    let bytes = m.ram(addr, size).unwrap();
                    if native {
                        assert_eq!(bytes, std::fs::read(path).unwrap(), "{label}");
                    } else {
                        std::fs::write(path, bytes).unwrap();
                    }
                }
            }
            let metadata = snapshot_metadata(&mut m);
            let dsp = &metadata["hardware"]["dsp_interface"];
            eprintln!(
                "AXSTATE {case} {native} t={} pc={} next={} wait={} mailbox={} handoff={}",
                m.time,
                dsp["core"]["pc"],
                dsp["next_step"],
                dsp["wait_period"],
                dsp["to_dsp"],
                dsp["uploads"][0]["audio_hle"]["fallback_reason"]
            );
            if native && !reason.is_empty() {
                assert!(
                    dsp["uploads"][0]["audio_hle"]["fallback_reason"]
                        .as_str()
                        .unwrap_or("")
                        .contains(reason),
                    "{case} {:?}",
                    dsp["uploads"][0]["audio_hle"]["fallback_reason"]
                );
            }
            [
                "core",
                "control",
                "from_dsp",
                "to_dsp",
                "registers",
                "next_step",
                "wait_period",
                "program",
            ]
            .map(|k| dsp[k].clone())
        };
        let exact = run(false);
        let native = run(true);
        fn mismatch(a: &serde_json::Value, b: &serde_json::Value, key: String) {
            if a == b {
                return;
            }
            if let Some(a) = a.as_array() {
                for (i, v) in a.iter().enumerate() {
                    mismatch(v, &b[i], format!("{key}[{i}]"));
                }
            } else if let Some(a) = a.as_object() {
                for (k, v) in a {
                    mismatch(v, &b[k], format!("{key}.{k}"));
                }
            } else {
                panic!("{key} exact {a} native {b}");
            }
        }
        for (k, (a, b)) in exact.iter().zip(&native).enumerate() {
            mismatch(a, b, format!("{case} {k}"));
        }
    }
}

#[test]
#[ignore = "measures the locally identified early AX program"]
fn measure_early_ax_command_07() {
    let out = std::path::PathBuf::from(std::env::var_os("ALCHEMII_AX_CMD07_DIR").unwrap());
    let upload = std::fs::read(std::env::var_os("ALCHEMII_EARLY_AX").unwrap()).unwrap();
    let words: Vec<_> = upload
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .collect();
    let mut m = ax_fixture_machine(
        &words,
        "be04d4ee80c858c79a5a140379095f13e86ae3a3a575a0a08683b1dcda4d1c77",
    );
    let mut seeds = [0; 32];
    for (i, record) in seeds[..27].as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let initial = (i as i32 + 1) * if i % 2 == 0 { 12345 } else { -12345 };
        *record = [
            (initial >> 16) as u16,
            initial as u16,
            ((i as i16 + 1) * if i % 2 == 0 { 3 } else { -3 }) as u16,
        ];
    }
    write_dsp_words(&mut m, 0xb000, &seeds);
    let input: Vec<u16> = (0..160)
        .flat_map(|i| {
            let value = (70000i32 + 1000 * i) * if i % 2 == 0 { 1 } else { -1 };
            [(value >> 16) as u16, value as u16]
        })
        .collect();
    write_dsp_words(&mut m, 0x18000, &input);
    run_ax_list(
        &mut m,
        &[
            0, 0, 0xb000, 7, 1, 0x8000, 6, 1, 0x2000, 0x0e, 1, 0x3000, 1, 0x4000, 0x0f,
        ],
        0x180,
    );
    for (name, addr, len) in [
        ("main", 0x12000, 1920),
        ("surround", 0x13000, 640),
        ("stereo", 0x14000, 640),
    ] {
        std::fs::write(out.join(name), m.ram(addr, len).unwrap()).unwrap();
    }
}

#[test]
#[ignore = "measures Melee operands using the local early AX program"]
fn measure_melee_delay_operands() {
    let out = std::path::PathBuf::from(std::env::var_os("ALCHEMII_AX_MELEE_DIR").unwrap());
    let source_control = std::env::var_os("ALCHEMII_AX_SOURCE_CONTROL").is_some();
    let upload = std::fs::read(std::env::var_os("ALCHEMII_EARLY_AX").unwrap()).unwrap();
    let words: Vec<_> = upload
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .collect();
    for case in [
        "M1-fixed",
        "M1-env",
        "M2-left",
        "M2-right",
        "M2-back",
        "M3-half",
        "M3-high",
        "M3-adpcm",
        "M3-loop",
        "M3-end",
        "M4",
        "M5",
        "M5-stopped",
    ] {
        let mut m = ax_fixture_machine(
            &words,
            "be04d4ee80c858c79a5a140379095f13e86ae3a3a575a0a08683b1dcda4d1c77",
        );
        if case.starts_with("M2") {
            m.set_dsp_batching(false);
        }
        let voices = if case == "M4" && !source_control {
            15
        } else {
            1
        };
        for i in 0..voices {
            let cursor = 0x1000 + 0x400 * i as u16;
            for b in 0..2 {
                let pcm = std::array::from_fn(|j| 64u16.wrapping_mul(1 + b * 160 + j as u16));
                ax_source(&mut m, cursor + b * 160, &pcm);
            }
            let adpcm = matches!(case, "M3-adpcm" | "M3-loop" | "M3-end");
            if adpcm {
                let packet = [0x0078, 0x7878, 0x7878, 0x7878];
                write_dsp_words(&mut m, 0x10000, &packet.repeat(48));
                start_aux(&mut m, 0x10000, u32::from(cursor) / 2, 384);
                advance(&mut m, 100);
            }
            let addr = 0xa100 + 0xc0 * i;
            let next = if i + 1 == voices { 0 } else { addr + 0xc0 };
            let env = case == "M1-env";
            let gain = if env {
                [0, 22283, 5717, 5475, 0, 0]
            } else {
                [18113, 17348, 8085, 7743, 11098, 10629]
            };
            let mut levels = [0; 18];
            for (j, g) in gain.into_iter().enumerate() {
                levels[2 * j] = g;
            }
            let mut v = ax_voice(addr as u16, next as u16, cursor, 3, levels);
            v[4] = 0;
            let ratio: u32 = match case {
                "M3-half" => 0x8000,
                "M3-high" => 117448,
                _ => 0x10000,
            };
            v[0x53] = (ratio >> 16) as u16;
            v[0x54] = ratio as u16;
            v[0x32] = if env { 22834 } else { 19923 };
            v[0x33] = if env { (-20i16) as u16 } else { 0 };
            v[0x38] = if adpcm { 0 } else { 0x0a };
            v[0x3a] = cursor;
            v[0x3c] = if matches!(case, "M3-loop" | "M3-end") {
                cursor + 0x37
            } else {
                cursor + 0x3ff
            };
            v[0x37] = u16::from(case == "M3-loop");
            v[7] = u16::from(case != "M5-stopped");
            let pos = match case {
                "M2-left" => [0, 0, 1, 0],
                "M2-right" => [0, 0, 0, 1],
                "M2-back" => [1, 0, 0, 0],
                "M1-env" | "M5" | "M5-stopped" => [0, 1, 0, 1],
                "M4" if i % 2 == 1 => [0, 1, 0, 1],
                _ => [1, 0, 1, 0],
            };
            let delay = 0x20040 + i * 0x300;
            v[0x1b] = u16::from(case != "M5" && !(case == "M4" && matches!(i, 3 | 10)));
            if source_control {
                v[0x1b] = 0;
                for j in 0..6 {
                    v[9 + 2 * j] = 0x8000;
                }
            }
            v[0x1c] = (delay >> 16) as u16;
            v[0x1d] = delay as u16;
            v[0x1e..0x22].copy_from_slice(&pos);
            write_dsp_words(&mut m, addr, &v[..96]);
            let mut buffer = [0xa5a5; 320];
            for (k, word) in buffer[32..288].iter_mut().enumerate() {
                *word = 0x7000 + k as u16;
            }
            write_dsp_words(&mut m, delay - 64, &buffer);
        }
        let mut commands = AX_VOICE_LIST.to_vec();
        commands.extend([
            4, 1, 0x5000, 1, 0x7000, 5, 1, 0x6000, 1, 0x8000, 6, 1, 0x2000, 0x0e, 1, 0x3000, 1,
            0x4000, 0x0f,
        ]);
        commands.resize(0xc0, 0);
        write_dsp_words(&mut m, 0x9000, &commands);
        for index in 1..=if case == "M5" { 3 } else { 2 } {
            if index != 1 {
                if case == "M5" && !source_control {
                    write(&mut m, 0xa100 + 0x36, 2, u32::from(index == 2));
                }
                send(&mut m, 0xcdd10003);
                advance(&mut m, 120);
            }
            eprintln!("MELEECASE {case} {index}");
            send(&mut m, 0xbabe0180);
            advance(&mut m, 120);
            send(&mut m, 0x9000);
            advance(&mut m, if voices > 1 { 1_800_000 } else { 300000 });
            assert_eq!(receive(&mut m), 0xdcd10002);
            let dest = out.join(format!("{case}-{index}"));
            std::fs::create_dir_all(&dest).unwrap();
            for (key, addr, len) in [
                ("main", 0x12000, 1920),
                ("surround", 0x13000, 640),
                ("stereo", 0x14000, 640),
                ("aux-a", 0x15000, 1920),
                ("aux-b", 0x16000, 1920),
            ] {
                std::fs::write(dest.join(key), m.ram(addr, len).unwrap()).unwrap();
            }
            for i in 0..voices {
                let guard = m.ram(0x20000 + i * 0x300, 640).unwrap();
                assert!(guard[..64].iter().chain(&guard[576..]).all(|&b| b == 0xa5));
                std::fs::write(dest.join(format!("buffer-{i}")), guard).unwrap();
                std::fs::write(
                    dest.join(format!("voice-{i}")),
                    m.ram(0xa100 + 0xc0 * i, 192).unwrap(),
                )
                .unwrap();
            }
        }
    }
}

#[test]
#[ignore = "measures stopped-voice scratch in the locally identified early AX program"]
fn measure_melee_stopped_delay_scratch() {
    const FIRST: u16 = 0xa100;
    const MIDDLE: u16 = 0xa1c0;
    const STOPPED: u16 = 0xa280;
    const HISTORY: u32 = 0x20040;
    const STOPPED_HISTORY: u32 = 0x20340;
    let out = std::path::PathBuf::from(std::env::var_os("ALCHEMII_AX_MELEE_DIR").unwrap());
    let upload = std::fs::read(std::env::var_os("ALCHEMII_EARLY_AX").unwrap()).unwrap();
    let words = upload
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .collect::<Vec<_>>();
    let mut records = vec![];
    for case in ["same_list", "next_list", "fresh_upload"] {
        let mut m = ax_fixture_machine(
            &words,
            "be04d4ee80c858c79a5a140379095f13e86ae3a3a575a0a08683b1dcda4d1c77",
        );
        m.set_dsp_batching(false);
        for (cursor, amplitude) in [(0x1000, 37), (0x1200, 91)] {
            ax_source(
                &mut m,
                cursor,
                &std::array::from_fn(|i| amplitude * (17 + i as u16)),
            );
        }
        let mut levels = [0; 18];
        levels[0] = 18113;
        levels[2] = 17348;
        for (addr, cursor, delay, active, buffer) in [
            (FIRST, 0x1000, true, true, HISTORY),
            (MIDDLE, 0x1200, false, true, 0),
            (STOPPED, 0x1000, true, false, STOPPED_HISTORY),
        ] {
            let next = match addr {
                FIRST => MIDDLE,
                MIDDLE if case != "next_list" => STOPPED,
                _ => 0,
            };
            let mut v = ax_voice(addr, next, cursor, 3, levels);
            v[4] = 0;
            v[7] = u16::from(active);
            v[0x53] = 1;
            v[0x1b] = u16::from(delay);
            v[0x1c] = (buffer >> 16) as u16;
            v[0x1d] = buffer as u16;
            v[0x1e] = 1;
            v[0x20] = 1;
            v[0x3a] = cursor;
            v[0x3c] = cursor + if addr == FIRST { 78 } else { 0x1ff };
            write_dsp_words(&mut m, addr.into(), &v[..96]);
        }
        let guard = [0xa5a5; 96];
        for buffer in [HISTORY, STOPPED_HISTORY] {
            write_dsp_words(&mut m, buffer - 64, &guard);
        }
        for list in 1..=if case == "next_list" { 2 } else { 1 } {
            let head = if list == 2 {
                STOPPED
            } else if case == "fresh_upload" {
                MIDDLE
            } else {
                FIRST
            };
            let mut commands = vec![
                0, 0, 0xb000, 7, 1, 0x9000, 2, 0, head, 3, 4, 1, 0x5000, 1, 0x7000, 5, 1, 0x6000,
                1, 0x8000, 0xe, 1, 0x3000, 1, 0x4000, 0xf,
            ];
            commands.resize(0xc0, 0);
            write_dsp_words(&mut m, 0x9000, &commands);
            if list == 2 {
                send(&mut m, 0xcdd1_0003);
                advance(&mut m, 120);
            }
            send(&mut m, 0xbabe_0180);
            advance(&mut m, 120);
            send(&mut m, 0x9000);
            let mut pending = vec![];
            if head == FIRST {
                pending.push(HISTORY);
            }
            if case != "next_list" || list == 2 {
                pending.push(STOPPED_HISTORY);
            }
            for addr in pending {
                let limit = m.time + 500_000;
                while m.ram(addr, 64).unwrap().iter().all(|&b| b == 0xa5) {
                    assert!(m.time < limit, "{case} missing write to {addr:x}");
                    advance(&mut m, 6);
                    half(&mut m, 0x20);
                }
                let bytes = m.ram(addr, 64).unwrap().to_vec();
                let meta = snapshot_metadata(&mut m);
                let regs = &meta["hardware"]["dsp_interface"]["registers"];
                assert_eq!(regs["main_low"].as_u64().unwrap(), u64::from(addr & 0xffff));
                for offset in [addr - 64, addr + 64] {
                    assert!(m.ram(offset, 64).unwrap().iter().all(|&b| b == 0xa5));
                }
                records.push(
                    serde_json::json!({"case":case,"list":list,"main_address":addr,
                    "local_address":regs["dsp_address"],"bytes":bytes,"cycle":m.time}),
                );
            }
            advance(&mut m, 300_000);
            assert_eq!(receive(&mut m), 0xdcd1_0002);
        }
    }
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(
        out.join("m6.json"),
        serde_json::to_vec_pretty(&records).unwrap(),
    )
    .unwrap();
    assert_eq!(records.len(), 5);
    for i in [0, 2] {
        assert_eq!(records[i]["local_address"], 0xd20);
        assert_ne!(records[i + 1]["bytes"], records[i]["bytes"]);
    }
    for i in [1, 3, 4] {
        assert_eq!(records[i]["local_address"], 0xd60);
        assert_eq!(records[i]["bytes"], records[1]["bytes"]);
    }
    let stopped = records[1]["bytes"].as_array().unwrap();
    assert_eq!(
        (stopped[0].as_u64(), stopped[1].as_u64()),
        (Some(0x32), Some(0xd3))
    );
    assert_eq!(
        (stopped[62].as_u64(), stopped[63].as_u64()),
        (Some(0x3d), Some(0xd8))
    );
}

#[test]
#[ignore = "measures scratch before the first active voice in the local early AX program"]
fn measure_melee_stopped_before_first_active() {
    let out = std::path::PathBuf::from(std::env::var_os("ALCHEMII_AX_MELEE_DIR").unwrap());
    let upload = std::fs::read(std::env::var_os("ALCHEMII_EARLY_AX").unwrap()).unwrap();
    let words = upload
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .collect::<Vec<_>>();
    let mut records = vec![];
    for (mono, native) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut m = ax_fixture_machine_mode(
            &words,
            "be04d4ee80c858c79a5a140379095f13e86ae3a3a575a0a08683b1dcda4d1c77",
            native,
        );
        let mut voice = ax_voice(0xa100, 0, 0x1000, 3, [0; 18]);
        voice[4] = 0;
        voice[7] = 0;
        voice[0x1b] = 1;
        voice[0x1c] = 2;
        voice[0x1d] = 64;
        write_dsp_words(&mut m, 0xa100, &voice[..96]);
        write_dsp_words(&mut m, 0x20000, &[0xa5a5; 96]);
        let input: Vec<u16> = (0..160).flat_map(|i| [0x1234u16, 0x7000 + i]).collect();
        if mono {
            write_dsp_words(&mut m, 0x19000, &input);
        }
        run_ax_list(
            &mut m,
            &[
                0, 0, 0xb000, 7, 1, 0x9000, 2, 0, 0xa100, 3, 4, 1, 0x5000, 1, 0x7000, 5, 1, 0x6000,
                1, 0x8000, 0xe, 1, 0x3000, 1, 0x4000, 0xf,
            ],
            0x180,
        );
        let buffer = m.ram(0x20000, 192).unwrap();
        assert!(
            buffer[..64]
                .iter()
                .chain(&buffer[128..])
                .all(|&b| b == 0xa5)
        );
        let expected: Vec<_> = input[..32]
            .iter()
            .flat_map(|word| word.to_be_bytes())
            .collect();
        if mono {
            assert_eq!(&buffer[64..128], expected);
        } else {
            assert_eq!(&buffer[64..128], &[0; 64]);
        }
        if native {
            let meta = snapshot_metadata(&mut m);
            assert_eq!(
                meta["hardware"]["dsp_interface"]["uploads"][0]["audio_hle"]["native_blocks"],
                1
            );
        } else {
            records.push(serde_json::json!({"nonzero_mono_input":mono,"bytes":&buffer[64..128]}));
        }
    }
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(
        out.join("before-first-active.json"),
        serde_json::to_vec_pretty(&records).unwrap(),
    )
    .unwrap();
}

#[test]
#[ignore = "uses the locally identified early AX program for Melee handoff"]
fn melee_delay_state_survives_checkpoint_and_task_switch() {
    use sha2::{Digest, Sha256};
    let image = std::fs::read(std::env::var_os("ALCHEMII_EARLY_AX").unwrap()).unwrap();
    let words: Vec<_> = image
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .collect();
    for boundary in [
        "switch",
        "unsupported",
        "reset",
        "overlap",
        "alias",
        "pointer",
        "position",
    ] {
        let run = |native: bool, restore: bool| {
            let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
            if native {
                m.request_audio_hle();
            }
            start_loader(&mut m);
            upload(&mut m, &words, 0, 0x10);
            advance(&mut m, 120);
            assert_eq!(receive(&mut m), 0xdcd10000);
            ax_source(
                &mut m,
                0x1000,
                &std::array::from_fn(|i| 64 * (i as u16 + 11)),
            );
            let mut levels = [0; 18];
            levels[0] = 18113;
            levels[2] = 17348;
            for (addr, next, run, history) in [(0xa100, 0xa1c0, 1, 0xc000), (0xa1c0, 0, 0, 0xc100)]
            {
                let mut v = ax_voice(addr, next, 0x1000, 3, levels);
                v[4] = 0;
                v[7] = run;
                v[8] = 0;
                v[0x1b] = 1;
                v[0x1d] = history;
                v[0x1e] = 1;
                v[0x20] = 1;
                v[0x53] = 1;
                v[0x37] = 1;
                v[0x3a] = 0x1000;
                v[0x3c] = 0x109f;
                write_dsp_words(&mut m, addr.into(), &v[..96]);
            }
            let mut commands = vec![
                0, 0, 0xb000, 7, 1, 0x9000, 2, 0, 0xa100, 3, 4, 1, 0x5000, 1, 0x7000, 5, 1, 0x6000,
                1, 0x8000, 0xe, 1, 0x3000, 1, 0x4000, 0xf,
            ];
            commands.resize(0xc0, 0);
            write_dsp_words(&mut m, 0x9000, &commands);
            for n in 0..4 {
                if n != 0 {
                    send(&mut m, 0xcdd10003);
                    advance(&mut m, 120);
                }
                send(&mut m, 0xbabe0180);
                advance(&mut m, 120);
                send(&mut m, 0x9000);
                advance(&mut m, 300_000);
                if n != 3 {
                    assert_eq!(receive(&mut m), 0xdcd10002);
                }
            }
            let retained = u16::from_be_bytes(m.ram(0xc100, 2).unwrap().try_into().unwrap());
            assert_ne!(retained, 0);
            if boundary == "switch" {
                send(&mut m, 0xcdd10001);
            } else if matches!(boundary, "unsupported" | "alias" | "pointer" | "position") {
                send(&mut m, 0xcdd10003);
            }
            if restore {
                let saved = m.save_state().unwrap();
                let mut fresh = machine(1_000_000, Profile::GameCube, Capture::default(), false);
                // Keep the same execution mode through the §1.2 checkpoint.
                if native {
                    fresh.request_audio_hle();
                }
                fresh.restore_state(&saved).unwrap();
                m = fresh;
            }
            assert!(receiving(&mut m));
            assert_eq!(receive(&mut m), 0xdcd10002);
            match boundary {
                "switch" => {
                    write_dsp_words(
                        &mut m,
                        0x17000,
                        &[0x16fc, 0x1234, 0x00c0, 0xd60, 0x00e0, 0xfffd, 0x0021, 0],
                    );
                    advance(&mut m, 1000);
                    for w in [0, 0, 0, 0x17000, 16, 0x200, 0x200, 0, 0, 0] {
                        send(&mut m, w);
                        advance(&mut m, 1000);
                    }
                    advance(&mut m, 2000);
                    assert_eq!(receive(&mut m), 0x92340000 | u32::from(retained));
                }
                "unsupported" | "alias" | "pointer" | "position" => {
                    advance(&mut m, 120);
                    // The exact program accepts this extra Main export.
                    match boundary {
                        "unsupported" => {
                            commands.splice(20..20, [6, 1, 0x2000]);
                        }
                        "alias" => write(&mut m, 0xa1c0 + 2 * 0x1d, 2, 0xc000),
                        "position" => write(&mut m, 0xa100 + 2 * 0x1e, 2, 2),
                        _ => {
                            commands[11] = 0x0180;
                            commands[12] = 0;
                        }
                    }
                    commands.truncate(0xc0);
                    write_dsp_words(&mut m, 0x9000, &commands);
                    for n in 0..3 {
                        if n != 0 {
                            send(&mut m, 0xcdd10003);
                            advance(&mut m, 120);
                        }
                        send(&mut m, 0xbabe0180);
                        advance(&mut m, 120);
                        send(&mut m, 0x9000);
                        advance(&mut m, 300000);
                        assert_eq!(receive(&mut m), 0xdcd10002);
                    }
                }
                _ => {
                    send(&mut m, 0xcdd10003);
                    advance(&mut m, 120);
                    send(&mut m, 0xbabe0180);
                    advance(&mut m, 120);
                    send(&mut m, 0x9000);
                    if boundary == "overlap" {
                        advance(&mut m, 32000);
                        write_dsp_words(&mut m, 0x18000, &[0x4abc; 160]);
                        start_aux(&mut m, 0x18000, 0x2000, 320);
                        advance(&mut m, 268000);
                        assert_eq!(receive(&mut m), 0xdcd10002);
                    } else {
                        advance(&mut m, 50000);
                        set_half(&mut m, 0x0a, SELECT | 1);
                        advance(&mut m, 3000);
                    }
                }
            }
            let saved = m.save_state().unwrap();
            let size = u32::from_be_bytes(saved[8..12].try_into().unwrap()) as usize;
            let meta: serde_json::Value = serde_json::from_slice(&saved[12..12 + size]).unwrap();
            let dsp = &meta["hardware"]["dsp_interface"];
            if native {
                assert_eq!(dsp["uploads"][0]["audio_hle"]["native_blocks"], 4);
                let reason = &dsp["uploads"][0]["audio_hle"]["fallback_reason"];
                if boundary == "overlap" {
                    assert_eq!(reason, "auxiliary transfer during list");
                } else {
                    assert!(reason.is_string(), "{boundary} restored={restore}");
                }
            }
            let selected = [
                "core",
                "registers",
                "control",
                "from_dsp",
                "to_dsp",
                "next_step",
                "audio",
                "aux_regs",
                "wait_period",
                "program",
            ]
            .map(|key| dsp[key].clone());
            (selected, Sha256::digest(&saved[12 + size..]).to_vec())
        };
        let exact = run(false, false);
        for restore in [false, true] {
            let fast = run(true, restore);
            for (i, (a, b)) in exact.0.iter().zip(&fast.0).enumerate() {
                assert_eq!(a, b, "{boundary} restored={restore} state {i}");
            }
            assert_eq!(exact.1, fast.1, "{boundary} restored={restore} memory");
        }
    }
}

#[test]
#[ignore = "uses the locally identified early AX program for live AI reloads"]
fn covered_ax_lists_preserve_live_ai_reloads() {
    use sha2::{Digest, Sha256};
    const T: u32 = 0x14000;
    const INITIAL: u32 = 0x30000;
    let image = std::fs::read(std::env::var_os("ALCHEMII_EARLY_AX").unwrap()).unwrap();
    let words = image
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .collect::<Vec<_>>();
    for variant in ["during_stereo", "before_voice", "stop_restart"] {
        let run = |native: bool| {
            let capture = Capture::default();
            let mut m = machine(1_000_000, Profile::GameCube, capture.clone(), false);
            if native {
                m.request_audio_hle();
            }
            eprintln!("AXRELOAD {variant} {native}");
            start_qualified_ax_list(&mut m, &words);
            let initial: Vec<_> = (0..320u16).map(|i| 0x6000 + i).collect();
            write_dsp_words(&mut m, INITIAL, &initial);
            let sentinel = [0xa55a; 320];
            write_dsp_words(&mut m, T, &sentinel);
            // Give each voice its own 160-sample loop. The 0x09 return then reads the
            // Main plane export, adding the voices to the changing 0x11 mono input.
            write_dsp_words(
                &mut m,
                0xa300 + 2 * 0x39,
                &[0, 0x1200, 0, 0x129f, 0, 0x1200],
            );
            let set_audio = |m: &mut Machine, addr: u32| {
                set_half(m, 0x30, addr >> 16);
                set_half(m, 0x32, addr & 0xffff);
                set_half(m, 0x36, 0x8014);
            };
            set_audio(&mut m, INITIAL);
            let mut outputs = vec![];
            let mut prior_output = [0xa5, 0x5a].repeat(320);
            for n in 0..4u16 {
                ax_source(
                    &mut m,
                    0x1000,
                    &std::array::from_fn(|i| 64 + 20 * n + 2 * i as u16),
                );
                ax_source(
                    &mut m,
                    0x1200,
                    &std::array::from_fn(|i| 130 + 30 * n + i as u16),
                );
                let mono: Vec<_> = (0..160u16).flat_map(|i| [0, 1000 + 4000 * n + i]).collect();
                write_dsp_words(&mut m, 0x24000, &mono);
                if n != 0 {
                    send(&mut m, 0xcdd10003);
                    advance(&mut m, 120);
                }
                send(&mut m, 0xbabe0180);
                advance(&mut m, 120);
                send(&mut m, 0x9000);
                let start = m.time;
                if n == 0 {
                    if variant == "before_voice" {
                        advance(&mut m, 120);
                    } else {
                        let offset = if variant == "during_stereo" { 0 } else { 128 };
                        while m.ram(T + offset, 2).unwrap() == [0xa5, 0x5a] {
                            assert!(m.time - start < 250000);
                            advance(&mut m, 6);
                            // This non-destructive ARAM-register read catches the DSP up to this slot.
                            half(&mut m, 0x20);
                        }
                        assert_eq!(m.ram(T + 256, 2).unwrap(), [0xa5, 0x5a]);
                    }
                    eprintln!("AXINTERVENTION {variant} {native} {}", m.time);
                    if variant == "stop_restart" {
                        set_half(&mut m, 0x36, 0x0014);
                        advance(&mut m, 6000);
                        set_half(&mut m, 0x36, 0x8014);
                    } else {
                        set_audio(&mut m, T);
                    }
                }
                let elapsed = m.time - start;
                advance(&mut m, 300_000 - elapsed);
                assert_eq!(receive(&mut m), 0xdcd10002);
                let pcm = m.ram(T, 640).unwrap().to_vec();
                let other = m.ram(INITIAL, 640).unwrap();
                assert!(
                    pcm.as_chunks::<4>()
                        .0
                        .iter()
                        .zip(prior_output.as_chunks::<4>().0)
                        .all(|(a, b)| a != b)
                );
                assert!(
                    pcm.as_chunks::<4>()
                        .0
                        .iter()
                        .all(|pair| !other.as_chunks::<4>().0.contains(pair))
                );
                prior_output.copy_from_slice(&pcm);
                let mut hash = Sha256::new();
                for (addr, len) in [
                    (T, 640),
                    (0x13000, 640),
                    (0x12000, 1920),
                    (0xa100, 192),
                    (0xa300, 192),
                ] {
                    hash.update(m.ram(addr, len).unwrap());
                }
                outputs.push(hash.finalize());
            }
            let meta = snapshot_metadata(&mut m);
            let dsp = &meta["hardware"]["dsp_interface"];
            if native {
                let selection = &dsp["uploads"][0]["audio_hle"];
                assert_eq!(selection["native_blocks"], 4);
                assert!(selection["fallback_reason"].is_null());
            }
            let state = [
                "audio",
                "core",
                "registers",
                "from_dsp",
                "to_dsp",
                "next_step",
                "control",
                "wait_period",
            ]
            .map(|k| dsp[k].clone());
            let blocks = capture.audio.borrow().clone();
            (outputs, state, blocks)
        };
        let exact = run(false);
        let fast = run(true);
        assert_eq!(exact.0, fast.0, "{variant} RAM");
        assert_eq!(exact.1, fast.1, "{variant} DSP and AI");
        assert_eq!(exact.2, fast.2, "{variant} PCM and publication time");
    }
}

#[test]
#[ignore = "requires the locally identified early AX program"]
fn early_ax_mail_intake_matches_exact_for_early_and_late_stores() {
    let image = std::fs::read(std::env::var_os("ALCHEMII_EARLY_AX").unwrap()).unwrap();
    let words: Vec<_> = image
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .collect();
    let run = |native| {
        let mut m = machine(1_000_000, Profile::GameCube, Capture::default(), false);
        if native {
            m.request_audio_hle();
        }
        start_qualified_ax_list(&mut m, &words);
        let mut times = Vec::new();
        let mut submit = |m: &mut Machine, mail: u32| {
            set_half(m, 0, mail >> 16);
            set_half(m, 2, mail & 0xffff);
            while half(m, 0) & 0x8000 != 0 {
                advance(m, 1);
            }
            times.push(m.time);
        };
        for i in 0..183 {
            if i != 0 {
                submit(&mut m, 0xcdd10003);
            }
            advance(&mut m, (7 * i) % 181 + 1);
            submit(&mut m, 0xbabe0180);
            advance(&mut m, (11 * i) % 181 + 1);
            submit(&mut m, 0x9000);
            advance(&mut m, 145_062 + i % 181);
            assert_eq!(receive(&mut m), 0xdcd10002);
        }
        if native {
            let meta = snapshot_metadata(&mut m);
            let selection = &meta["hardware"]["dsp_interface"]["uploads"][0]["audio_hle"];
            assert_eq!(selection["native_blocks"], 183);
            assert!(selection["fallback_reason"].is_null());
        }
        times
    };
    assert_eq!(run(false), run(true));
}
