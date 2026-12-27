#![cfg_attr(test, allow(clippy::unwrap_used))]

use alchemii_runtime::{
    Config, HardwareConfig, Host, INTERFACE_VERSION, Machine, NullBus, Profile, Region,
    RuntimeTable, Stop,
    hw::{CP, FIFO, PE, PI},
    ppc::{Access, HID2_LCE, State, Store, evaluate, lower},
};

struct Silent;
impl Host for Silent {}

fn machine(profile: Profile) -> Machine {
    let mut machine = Machine::new(Config::new(profile), NullBus);
    machine.attach_gamecube(HardwareConfig::default(), Vec::new(), None, Silent);
    machine.cpu.pc = 0x4000;
    machine
        .write_physical(0x4000, &0x4800_0000u32.to_be_bytes())
        .unwrap();
    machine
}

fn put(m: &mut Machine, address: u32, width: u8, value: u64) {
    m.store(Store {
        access: Access { address, width },
        value,
    })
    .unwrap();
}

fn get(m: &mut Machine, address: u32, width: u8) -> u64 {
    m.load(Access { address, width }).unwrap()
}

/// The enables and what is pending, as bits 0 to 3 of the pixel engine's interrupt register.
/// The register reads back only the enables, so what is pending shows as interrupt causes
/// while both are enabled.
fn pe_interrupt(m: &mut Machine) -> u64 {
    let enables = get(m, PE + 0xa, 2);
    assert_eq!(enables & !3, 0);
    put(m, PE + 0xa, 2, 3);
    let cause = get(m, PI, 4);
    put(m, PE + 0xa, 2, enables);
    enables | (cause >> 9 & 1) << 2 | (cause >> 10 & 1) << 3
}

fn cp(m: &mut Machine, offset: u32, value: u32) {
    put(m, CP + offset, 4, u64::from(value.rotate_left(16)));
}

fn pi(m: &mut Machine, base: u32, end: u32, write: u32) {
    for (offset, value) in [(12, base), (16, end), (20, write)] {
        put(m, PI + offset, 4, value.into());
    }
}

fn at(m: &mut Machine, cycle: u64) {
    assert_eq!(m.run(cycle - m.time), Stop::Budget);
    assert_eq!(m.time, cycle);
}

#[test]
fn every_fifo_port_width_and_offset_gathers_in_order() {
    let mut m = machine(Profile::GameCube);
    pi(&mut m, 0x8000, 0x8fe0, 0x8000);
    let mut expected = Vec::new();
    for width in [1, 2, 4, 8] {
        for offset in 0..32 {
            let bytes = [offset, 1, 2, 3, 4, 5, 6, 7];
            put(
                &mut m,
                FIFO + u32::from(offset),
                width,
                u64::from_be_bytes(bytes),
            );
            assert_eq!(get(&mut m, FIFO + u32::from(offset), width), 0);
            expected.extend_from_slice(&bytes[8 - width as usize..]);
            assert_eq!(m.read_spr(921).unwrap() & 1, 0);
        }
    }
    assert_eq!(m.fifo_bytes(), expected.len() as u64);
    assert_eq!(m.ram(0x8000, expected.len()).unwrap(), expected);
    put(&mut m, FIFO, 4, 0xdead_beef);
    assert_eq!(m.read_spr(921).unwrap(), 0);
    m.write_spr(921, 0xfedc_ba99).unwrap();
    assert_eq!(m.read_spr(921).unwrap(), 0xfedc_ba80);
    for _ in 0..4 {
        put(&mut m, FIFO + 31, 8, 0xfeed_ca7e_beef_face);
    }
    assert_eq!(
        m.ram(0x8000 + expected.len() as u32, 32).unwrap(),
        0xfeed_ca7e_beef_faceu64.to_be_bytes().repeat(4)
    );
}

#[test]
fn locked_cache_dma_both_directions_and_gather_port() {
    let mut m = machine(Profile::Wii);
    m.write_spr(920, HID2_LCE).unwrap();
    let bytes: Vec<_> = (0..160).map(|i| i as u8).collect();
    m.write_physical(0x1000_8000, &bytes).unwrap();
    let cache = 0xe000_0040;
    m.write_spr(922, 0x1000_8001).unwrap();
    m.write_spr(923, cache | 16 | 4 | 2).unwrap(); // 5 blocks, memory to cache
    assert_eq!(m.read_spr(923).unwrap(), cache | 16 | 4);
    assert_eq!(get(&mut m, cache + 4, 4), 0x0405_0607);
    m.write_spr(922, 0x9001).unwrap();
    m.write_spr(923, cache | 4 | 2).unwrap();
    assert_eq!(m.ram(0x9000, 160).unwrap(), bytes);
    pi(&mut m, 0xa000, 0xafe0, 0xa000);
    put(&mut m, FIFO, 1, 0xf0);
    m.write_spr(922, FIFO | 1).unwrap();
    m.write_spr(923, cache | 4 | 2).unwrap();
    assert_eq!(m.fifo_bytes(), 161);
    assert_eq!(m.read_spr(921).unwrap() & 1, 0);
    put(&mut m, FIFO, 8, 0);
    for _ in 0..23 {
        put(&mut m, FIFO, 1, 0);
    }
    assert_eq!(
        m.ram(0xa000, 161).unwrap(),
        [&[0xf0], bytes.as_slice()].concat()
    );
    m.write_spr(920, 0).unwrap();
    m.write_spr(922, 0xb000).unwrap();
    m.write_spr(923, cache | 4 | 2).unwrap();
    assert_eq!(m.ram(0xb000, 32).unwrap(), [0; 32]);
}

#[test]
fn ring_wrap_and_unlinked_recording_on_both_consoles() {
    for (profile, flag, base) in [
        (Profile::GameCube, 1 << 26, 0x8000),
        (Profile::Wii, 1 << 29, 0x1000_8000),
    ] {
        let mut m = machine(profile);
        let alias = if profile == Profile::GameCube {
            0xe400_0000
        } else {
            0xe000_0000
        };
        pi(
            &mut m,
            alias | base,
            alias | (base + 32),
            alias | (base + 32),
        );
        cp(&mut m, 0x34, alias | base);
        for _ in 0..4 {
            put(&mut m, FIFO + 30, 8, 0x0102_0304_0506_0708);
        }
        assert_eq!(get(&mut m, PI + 20, 4), u64::from(flag | base));
        assert_eq!(get(&mut m, CP + 0x30, 4), 0);
        assert_eq!(get(&mut m, CP + 0x34, 4), u64::from(base.rotate_left(16)));
        assert_eq!(
            m.ram(base + 32, 32).unwrap(),
            0x0102_0304_0506_0708u64.to_be_bytes().repeat(4)
        );
        for _ in 0..4 {
            put(&mut m, FIFO + 30, 8, u64::MAX);
        }
        assert_eq!(get(&mut m, PI + 20, 4), u64::from(flag | (base + 32)));
        put(&mut m, PI + 20, 4, (flag | base | 3).into());
        assert_eq!(get(&mut m, PI + 20, 4), u64::from(base));
    }
}

// The finish BP command straddles the FIFO wrap. Both draws use an empty
// descriptor, so their headers alone give the vertex timing.
const FIRST: [u32; 8] = [0xb800_0361, 0x4700_1234, 0, 0, 0, 0, 0, 0x61];
const SECOND: [u32; 8] = [0x4500_0002, 0xb800_0261, 0x4800_cafe, 0, 0, 0, 0, 0];

#[test]
fn watermarks_breakpoint_wrap_and_busy_timing() {
    for profile in [Profile::GameCube, Profile::Wii] {
        let mut m = machine(profile);
        pi(&mut m, 0x8000, 0x8020, 0x8020);
        for (offset, value) in [
            (0x20, 0x8000),
            (0x24, 0x8020),
            (0x28, 32),
            (0x2c, 32),
            (0x34, 0x8020),
            (0x38, 0x8020),
            (0x3c, 0x8000),
        ] {
            cp(&mut m, offset, value);
        }
        put(&mut m, CP + 2, 2, 0x14);
        for block in [FIRST, SECOND] {
            for word in block {
                put(&mut m, FIFO, 4, word.into());
            }
        }
        assert_eq!(get(&mut m, CP, 2), 13);
        assert_eq!(get(&mut m, PI, 4) & 0xe00, 0x800);
        put(&mut m, CP + 2, 2, 0x3f);
        assert_eq!(get(&mut m, CP, 2), 16);
        assert_eq!(get(&mut m, CP + 0x30, 4), 0x0020_0000);
        assert_eq!(get(&mut m, PI, 4) & 0xe00, 0x800);
        at(&mut m, 28);
        assert_eq!(get(&mut m, CP, 2), 28);
        cp(&mut m, 0x3c, 0x9000);
        assert_eq!(get(&mut m, CP, 2), 2);
        assert_eq!(get(&mut m, CP + 0x38, 4), 0x8020_0000);
        assert_eq!(get(&mut m, PI, 4) & 0xe00, 0x800);
        at(&mut m, 43);
        assert_eq!(pe_interrupt(&mut m), 0);
        at(&mut m, 44);
        assert_eq!(pe_interrupt(&mut m), 8);
        assert_eq!(get(&mut m, PE + 0xe, 2), 0x1234);
        at(&mut m, 52);
        assert_eq!(get(&mut m, CP, 2), 14);
        assert_eq!(pe_interrupt(&mut m), 12);
        assert_eq!(get(&mut m, PE + 0xe, 2), 0xcafe);
    }
}

/// A program ends a frame with the breakpoint at the write pointer and waits for its interrupt
/// before it writes more.
#[test]
fn breakpoint_at_the_write_pointer_interrupts_with_nothing_left_to_read() {
    for profile in [Profile::GameCube, Profile::Wii] {
        for enabled_first in [false, true] {
            let mut m = machine(profile);
            pi(&mut m, 0x8000, 0x8fe0, 0x8000);
            for (offset, value) in [
                (0x20, 0x8000),
                (0x24, 0x8fe0),
                (0x34, 0x8000),
                (0x38, 0x8000),
                (0x3c, 0x8020),
            ] {
                cp(&mut m, offset, value);
            }
            put(&mut m, CP + 2, 2, if enabled_first { 0x33 } else { 0x11 });
            for _ in 0..8 {
                assert_eq!(get(&mut m, PI, 4) & 0x800, 0);
                put(&mut m, FIFO, 4, 0);
            }
            assert_eq!(get(&mut m, CP + 0x30, 4), 0);
            if !enabled_first {
                assert_eq!(get(&mut m, PI, 4) & 0x800, 0);
                put(&mut m, CP + 2, 2, 0x33);
            }
            assert_eq!(get(&mut m, CP, 2) & 16, 16);
            assert_eq!(get(&mut m, PI, 4) & 0x800, 0x800);
            // Without the breakpoint the interrupt goes and reading continues.
            put(&mut m, CP + 2, 2, 0x11);
            assert_eq!(get(&mut m, CP, 2) & 16, 0);
            assert_eq!(get(&mut m, PI, 4) & 0x800, 0);
            for _ in 0..8 {
                put(&mut m, FIFO, 4, 0);
            }
            assert_eq!(get(&mut m, CP + 0x30, 4), 0);
            assert_eq!(get(&mut m, CP + 0x38, 4), 0x8040_0000);
        }
    }
}

const WRITE: u32 = 0x90a4_0000; // stw r5,0(r4)
const BRANCH: u32 = 0x4800_0000;
fn translated(m: &mut Machine, id: u32, due: u64) {
    let word = [WRITE, BRANCH][id as usize - 1];
    m.compiled_instruction(due, word, |m| evaluate(m, &lower(word)));
}

fn irq_scenario(fallback: bool, restore_after: Option<u64>) -> Vec<u64> {
    const REGION: Region = Region {
        module: 0,
        section: 0,
        address: Some(0x5000),
        original: &[0x90, 0xa4, 0, 0, 0x48, 0, 0, 0],
        entries: &[0, 0, 0, 1, 0, 0, 0, 2],
        relocations: &[],
        unresolved_offset: None,
        run: translated,
    };
    static TABLE: RuntimeTable = RuntimeTable {
        version: INTERFACE_VERSION,
        regions: &[REGION],
    };
    fn setup() -> Machine {
        let mut m = machine(Profile::GameCube);
        m.write_physical(0x5000, REGION.original).unwrap();
        m.install(&TABLE).unwrap();
        m
    }
    let mut m = setup();
    m.force_fallback(fallback);
    pi(&mut m, 0x8000, 0x8020, 0x8020);
    for (offset, value) in [
        (0x20, 0x8000),
        (0x24, 0x8020),
        (0x34, 0x8020),
        (0x38, 0x8020),
    ] {
        cp(&mut m, offset, value);
    }
    put(&mut m, CP + 2, 2, 0x11);
    m.cpu.gpr[4] = FIFO;
    m.cpu.gpr[5] = FIRST[7];
    for &word in &FIRST[..7] {
        put(&mut m, FIFO, 4, word.into());
    }
    m.cpu.pc = 0x5000;
    at(&mut m, 1);
    if restore_after == Some(1) {
        let snapshot = m.save_state().unwrap();
        drop(m);
        m = setup();
        m.restore_state(&snapshot).unwrap();
    }
    for &word in &SECOND[..7] {
        put(&mut m, FIFO, 4, word.into());
    }
    m.cpu.gpr[5] = SECOND[7];
    m.cpu.pc = 0x5000;
    at(&mut m, 2);
    if restore_after == Some(2) {
        let snapshot = m.save_state().unwrap();
        drop(m);
        m = setup();
        m.restore_state(&snapshot).unwrap();
    }
    let mut observed = Vec::new();
    for cycle in [43, 44, 51, 52] {
        at(&mut m, cycle);
        observed.push(pe_interrupt(&mut m));
        observed.push(get(&mut m, PE + 0xe, 2));
        observed.push(get(&mut m, PI, 4) & 0x600);
    }
    put(&mut m, PE + 0xa, 2, 3);
    observed.push(get(&mut m, PI, 4) & 0x600);
    put(&mut m, PE + 0xa, 2, 7);
    observed.push(get(&mut m, PI, 4) & 0x600);
    put(&mut m, PE + 0xa, 2, 11);
    observed.push(get(&mut m, PI, 4) & 0x600);
    assert_eq!(m.translated > 0, !fallback);
    observed
}

#[test]
fn finish_and_token_interrupts_match_with_fallback_and_restore() {
    let expected = [
        0, 0x1234, 0, 8, 0x1234, 0, 8, 0x1234, 0, 12, 0xcafe, 0, 0x600, 0x400, 0,
    ];
    for fallback in [false, true] {
        for restore_after in [None, Some(1), Some(2)] {
            assert_eq!(irq_scenario(fallback, restore_after), expected);
        }
    }
}

#[test]
fn display_list_token_and_finish_timing_match_after_restore() {
    let mut list = [0; 32];
    list[..5].copy_from_slice(&bp(0x48, 0x1234));
    list[5..8].copy_from_slice(&[0xBC, 0, 2]);
    list[8..13].copy_from_slice(&bp(0x45, 2));
    let call = [0x40, 0, 0, 0xa0, 0, 0, 0, 0, 32];

    for restore in [false, true] {
        let mut m = machine(Profile::GameCube);
        fifo_setup(&mut m);
        m.write_physical(0xa000, &list).unwrap();
        stream(&mut m, &call);
        at(&mut m, 24);
        assert_eq!(pe_interrupt(&mut m), 12);
        put(&mut m, PE + 0xa, 2, 12);

        if restore {
            let saved = m.save_state().unwrap();
            drop(m);
            m = machine(Profile::GameCube);
            m.restore_state(&saved).unwrap();
        }
        stream(&mut m, &call);
        for (cycle, pending) in [(39, 0), (40, 4), (47, 4), (48, 12)] {
            at(&mut m, cycle);
            assert_eq!(pe_interrupt(&mut m), pending);
        }
        assert_eq!(get(&mut m, PE + 0xe, 2), 0x1234);
    }
}

/// Both events pending with both interrupts enabled, from commands that follow each other.
fn token_and_finish(host: impl Host + 'static, enables: u64, commands: &[(u8, u32)]) -> Machine {
    let mut m = Machine::new(Config::new(Profile::Wii), NullBus);
    m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, host);
    m.cpu.pc = 0x4000;
    m.write_physical(0x4000, &0x4800_0000u32.to_be_bytes())
        .unwrap();
    fifo_setup(&mut m);
    put(&mut m, PE + 0xa, 2, enables);
    registers(&mut m, commands);
    let later = m.time + 200;
    at(&mut m, later);
    m
}

const TOKEN: (u8, u32) = (0x48, 0x1234);
const FINISH: (u8, u32) = (0x45, 2);

fn causes(m: &mut Machine) -> u64 {
    get(m, PI, 4) & 0x600
}

/// Specification 02b section 9, item 4: a handler that reads the interrupt register, sets its
/// own bit and writes the word back acknowledges its own event and never the other one.
#[test]
fn acknowledging_a_token_by_read_modify_write_keeps_the_finish() {
    for commands in [[TOKEN, FINISH], [FINISH, TOKEN]] {
        for (first, second) in [((4, 0x200), (8, 0x400)), ((8, 0x400), (4, 0x200))] {
            for read_back in [false, true] {
                for restore in [false, true] {
                    let mut m = token_and_finish(Silent, 3, &commands);
                    if restore {
                        let saved = m.save_state().unwrap();
                        m = machine(Profile::Wii);
                        m.restore_state(&saved).unwrap();
                    }
                    assert_eq!(causes(&mut m), 0x600);
                    for ((own, _), left) in [(first, second.1), (second, 0)] {
                        let enables = if read_back {
                            get(&mut m, PE + 0xa, 2)
                        } else {
                            3
                        };
                        assert_eq!(enables, 3);
                        put(&mut m, PE + 0xa, 2, enables | own);
                        assert_eq!(causes(&mut m), left);
                    }
                    assert_eq!(get(&mut m, PE + 0xe, 2), 0x1234);
                }
            }
        }
    }
}

#[test]
fn interrupt_register_writes_acknowledge_ones_and_replace_the_enables() {
    /// A value written, then the causes and the register after it.
    type Write = (u64, u64, u64);
    let both = [TOKEN, FINISH];
    let cases: [(u64, &[Write]); 5] = [
        (3, &[(15, 0, 3)]),
        (3, &[(3, 0x600, 3)]),
        (3, &[(4, 0, 0), (2, 0x400, 2)]),
        (2, &[(2 | 8, 0, 2), (3, 0x200, 3)]),
        (0, &[(3, 0x600, 3)]),
    ];
    for (enables, writes) in cases {
        let mut m = token_and_finish(Silent, enables, &both);
        for &(value, cause, register) in writes {
            put(&mut m, PE + 0xa, 2, value);
            assert_eq!(
                (causes(&mut m), get(&mut m, PE + 0xa, 2)),
                (cause, register)
            );
        }
    }
}

#[test]
fn a_finish_counts_once_until_it_is_acknowledged() {
    let mut m = token_and_finish(Silent, 3, &[FINISH, FINISH]);
    put(&mut m, PE + 0xa, 2, 3 | 8);
    assert_eq!(causes(&mut m), 0);
    registers(&mut m, &[FINISH]);
    // Too early: nothing is pending yet.
    put(&mut m, PE + 0xa, 2, 3 | 8);
    assert_eq!(causes(&mut m), 0);
    let later = m.time + 200;
    at(&mut m, later);
    assert_eq!(causes(&mut m), 0x400);
}

/// A program that polls the register for a finish would wait for ever, so the log says it once.
#[test]
fn polling_for_a_finish_with_its_interrupt_disabled_is_reported_once() {
    #[derive(Clone, Default)]
    struct Log(std::rc::Rc<std::cell::RefCell<Vec<String>>>);
    impl Host for Log {
        fn log(&mut self, line: &str) {
            self.0.borrow_mut().push(line.to_owned());
        }
    }
    for (enables, commands, lines) in [
        (0, [TOKEN, FINISH], 1),
        (1, [TOKEN, FINISH], 1),
        (2, [TOKEN, FINISH], 0),
        (0, [TOKEN, TOKEN], 0),
    ] {
        let log = Log::default();
        let mut m = token_and_finish(log.clone(), enables, &commands);
        for _ in 0..3 {
            assert_eq!(get(&mut m, PE + 0xa, 2), enables);
        }
        assert_eq!(log.0.borrow().len(), lines, "{:?}", log.0.borrow());
    }
}

#[test]
fn wpe_gathers_cache_inhibited_stores_to_the_programmed_ram_address() {
    let mut m = machine(Profile::GameCube);
    m.map_boot_memory();
    m.cpu.msr = alchemii_runtime::ppc::MSR_DR;
    m.write_spr(921, 0x8000).unwrap();
    put(&mut m, 0xc000_8000, 4, 0xfade_bead);
    assert_eq!(m.ram(0x8000, 4).unwrap(), 0xfade_beadu32.to_be_bytes());
    m.write_spr(920, 1 << 30).unwrap();
    put(&mut m, 0x8000_8000, 4, 0xdead_beef);
    assert_eq!(m.ram(0x8000, 4).unwrap(), 0xdead_beefu32.to_be_bytes());
    for i in 0..8u32 {
        put(&mut m, 0xc000_8000, 4, u64::from(i));
        if i < 7 {
            assert_eq!(m.read_spr(921).unwrap(), 0x8000);
            assert_eq!(m.ram(0x8000, 4).unwrap(), 0xdead_beefu32.to_be_bytes());
        }
    }
    assert_eq!(m.read_spr(921).unwrap(), 0x8000);
    let expected: Vec<_> = (0..8u32).flat_map(u32::to_be_bytes).collect();
    assert_eq!(m.ram(0x8000, 32).unwrap(), expected);
}

const EFB: u32 = 0x0800_0000;
const DEPTH: u32 = 0x0840_0000;
#[path = "graphics/aspect.rs"]
mod aspect;
#[path = "graphics/guest.rs"]
mod guest;
use guest::{
    COPY_OUT, FILTER_CENTER, bp, bp_commands, draw_command, fifo_words, projection, rectangle,
    texture_coordinates,
};

fn fifo_setup(m: &mut Machine) {
    pi(m, 0x8000, 0x8fe0, 0x8000);
    for (offset, value) in [
        (0x20, 0x8000),
        (0x24, 0x8fe0),
        (0x34, 0x8000),
        (0x38, 0x8000),
    ] {
        cp(m, offset, value);
    }
    put(m, CP + 2, 2, 0x11);
}

fn stream(m: &mut Machine, commands: &[u8]) {
    for word in fifo_words(commands) {
        put(m, FIFO, 4, word.into());
    }
}

fn registers(m: &mut Machine, values: &[(u8, u32)]) {
    let commands: Vec<_> = values
        .iter()
        .flat_map(|&(reg, value)| bp(reg, value))
        .collect();
    stream(m, &commands);
}

#[test]
fn efb_access_pixel_formats_masks_alpha_and_depth_tests() {
    let mut m = machine(Profile::GameCube);
    fifo_setup(&mut m);
    put(&mut m, PE + 2, 2, 0x18);
    put(&mut m, PE + 8, 2, 2);
    let pixel = EFB + (527 << 12) + 639 * 4;
    let depth = pixel | (1 << 22);
    put(&mut m, pixel, 4, 0xbd_e1_92_47);
    assert_eq!(get(&mut m, pixel, 4), 0xff_e1_92_47);

    registers(&mut m, &[(0x43, 1)]);
    put(&mut m, pixel, 4, 0xbd_e1_92_47);
    assert_eq!(get(&mut m, pixel, 4), 0xbe_e3_92_45);
    put(&mut m, PE + 2, 2, 8);
    put(&mut m, pixel, 4, 0x23_04_08_0c);
    assert_eq!(get(&mut m, pixel, 4), 0xbe_04_08_0c);
    put(&mut m, PE + 2, 2, 0x10);
    put(&mut m, PE + 4, 2, 0x17e);
    put(&mut m, pixel, 4, 0);
    assert_eq!(get(&mut m, pixel, 4), 0x7d_04_08_0c);
    for (mode, expected) in [(0, 0x00_04_08_0c), (1, 0xff_04_08_0c), (2, 0x7d_04_08_0c)] {
        put(&mut m, PE + 8, 2, mode);
        assert_eq!(get(&mut m, pixel, 4), expected);
    }

    registers(&mut m, &[(0x43, 2)]);
    put(&mut m, PE + 2, 2, 0x18);
    put(&mut m, pixel, 4, 0xbd_e1_92_47);
    assert_eq!(get(&mut m, pixel, 4), 0xff_e7_92_42);
    put(&mut m, PE, 2, 0x1f);
    put(&mut m, depth, 4, 0x0065_4321);
    assert_eq!(get(&mut m, depth, 4), 0x65_43_00);
    put(&mut m, PE, 2, 0x13);
    put(&mut m, depth, 4, 0x0065_4300);
    assert_eq!(get(&mut m, depth, 4), 0x65_43_00);
    put(&mut m, depth, 4, 0x0050_60ff);
    assert_eq!(get(&mut m, depth, 4), 0x50_60_00);
    put(&mut m, PE, 2, 0x0f);
    put(&mut m, depth, 4, 0xffffff);
    assert_eq!(get(&mut m, depth, 4), 0x50_60_00);
    registers(&mut m, &[(0x43, 3)]);
    assert_eq!(get(&mut m, pixel, 4), 0xff_50_60_00);
    for format in 4..=7 {
        registers(&mut m, &[(0x43, format)]);
        put(&mut m, pixel, 4, 0x01_02_03_04);
        assert_eq!(get(&mut m, pixel, 4), 0xff_02_03_04);
    }
    put(&mut m, EFB + 640 * 4, 4, u32::MAX.into());
    assert_eq!(get(&mut m, EFB + 640 * 4, 4), 0);
    assert_eq!(get(&mut m, EFB + (528 << 12), 4), 0);
}

fn copy_format(code: u32) -> u32 {
    ((code & 7) << 4) | (code & 8)
}

#[test]
fn every_texture_copy_format_with_partial_tiles_and_intensity() {
    let mut m = machine(Profile::GameCube);
    fifo_setup(&mut m);
    put(&mut m, PE + 2, 2, 0x18);
    put(&mut m, PE, 2, 0x1f);
    registers(
        &mut m,
        &[
            (0x43, 1),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 4),
            (0x53, FILTER_CENTER),
        ],
    );
    // RGBA6 preserves these widened channels exactly.
    put(&mut m, EFB, 4, 0xaa_c3_82_41);
    let samples: &[&[u8]] = &[
        &[0xcc],
        &[0xc3],
        &[0xac],
        &[0xaa, 0xc3],
        &[0xc4, 0x08],
        &[0x5c, 0x84],
        &[],
        &[0xaa],
        &[0xc3],
        &[0x82],
        &[0x41],
        &[0x82, 0xc3],
        &[0x41, 0x82],
    ];
    for (code, sample) in samples.iter().enumerate() {
        registers(&mut m, &[(0x52, copy_format(code as u32))]);
        let expected = if code == 6 {
            [[0xaa, 0xc3].repeat(16), [0x82, 0x41].repeat(16)].concat()
        } else {
            sample.repeat(32 / sample.len())
        };
        assert_eq!(
            m.ram(COPY_OUT, expected.len()).unwrap(),
            expected,
            "format {code}"
        );
    }
    put(&mut m, EFB, 4, 0xff_c3_82_41);
    registers(&mut m, &[(0x52, copy_format(5))]);
    assert_eq!(m.ram(COPY_OUT, 32).unwrap(), [0xe2, 0x08].repeat(16));
    put(&mut m, EFB, 4, 0xaa_c3_82_41);
    // Y = ((66*195 + 129*130 + 25*65 + 128) >> 8) + 16 = 138.
    for (code, sample) in [
        (0, &[0x88][..]),
        (1, &[138]),
        (2, &[0xa8]),
        (3, &[0xaa, 138]),
    ] {
        registers(&mut m, &[(0x52, copy_format(code) | (1 << 15))]);
        assert_eq!(
            m.ram(COPY_OUT, 32).unwrap(),
            sample.repeat(32 / sample.len())
        );
    }

    registers(&mut m, &[(0x43, 3)]);
    put(&mut m, DEPTH, 4, 0xab_cd_ef);
    for (code, sample) in [
        (0, &[0xaa][..]),
        (1, &[0xab]),
        (3, &[0xab, 0xcd]),
        (6, &[]),
        (8, &[0xab]),
        (9, &[0xcd]),
        (10, &[0xef]),
        (11, &[0xcd, 0xab]),
        (12, &[0xcd, 0xef]),
    ] {
        registers(&mut m, &[(0x52, copy_format(code))]);
        let expected = if code == 6 {
            [[0xff, 0xab].repeat(16), [0xcd, 0xef].repeat(16)].concat()
        } else {
            sample.repeat(32 / sample.len())
        };
        assert_eq!(
            m.ram(COPY_OUT, expected.len()).unwrap(),
            expected,
            "depth format {code}"
        );
    }
}

#[test]
fn copy_filter_clamps_gamma_half_size_scale_and_clear_masks() {
    let mut m = machine(Profile::GameCube);
    fifo_setup(&mut m);
    put(&mut m, PE + 2, 2, 0x18);
    put(&mut m, PE, 2, 0x1f);
    registers(&mut m, &[(0x43, 1), (0x4b, COPY_OUT >> 5), (0x4d, 1)]);
    for (y, grey) in [0u32, 0x41, 0x82, 0xc3].into_iter().enumerate() {
        put(
            &mut m,
            EFB + ((y as u32) << 12),
            4,
            u64::from(0xff00_0000 | (grey * 0x010101)),
        );
    }
    // 16,32,16 collapsed taps. The rectangle starts on the second EFB line.
    registers(
        &mut m,
        &[
            (0x49, 1 << 10),
            (0x4a, 1 << 10),
            (0x53, 16 | (32 << 12)),
            (0x54, 16 << 6),
        ],
    );
    for (clamp, expected) in [
        (0, [65, 130]),
        (1, [81, 130]),
        (2, [65, 113]),
        (3, [81, 113]),
    ] {
        registers(&mut m, &[(0x52, 0x10 | clamp)]);
        let bytes = m.ram(COPY_OUT, 32).unwrap();
        assert_eq!([bytes[0], bytes[8]], expected);
    }
    registers(
        &mut m,
        &[(0x52, 0x10 | (1 << 7)), (0x53, FILTER_CENTER), (0x54, 0)],
    );
    assert_eq!(m.ram(COPY_OUT, 1).unwrap(), &[114]);
    registers(&mut m, &[(0x52, 0x10 | (2 << 7))]);
    assert_eq!(m.ram(COPY_OUT, 1).unwrap(), &[137]);

    put(&mut m, EFB + 0x1004, 4, 0xff_82_82_82);
    put(&mut m, EFB + 0x2004, 4, 0xff_c3_c3_c3);
    registers(&mut m, &[(0x4a, 1 | (1 << 10)), (0x52, 0x10 | (1 << 9))]);
    assert_eq!(m.ram(COPY_OUT, 32).unwrap(), &[130; 32]);

    registers(
        &mut m,
        &[
            (0x41, 8),
            (0x40, 0x11),
            (0x4a, 1 | (2 << 10)),
            (0x4e, 128),
            (0x4f, 0x99_41),
            (0x50, 0x4141),
            (0x51, 0x765432),
            (0x52, (1 << 10) | (1 << 11) | (1 << 14)),
        ],
    );
    for (row, expected) in [
        [72, 128, 128, 128],
        [72, 128, 128, 128],
        [128, 128, 184, 128],
        [128, 128, 184, 128],
        [184, 128, 16, 128],
    ]
    .into_iter()
    .enumerate()
    {
        // Chroma is neutral for all grey pairs, including the last partial row.
        let bytes = m.ram(COPY_OUT + row as u32 * 32, 4).unwrap();
        assert_eq!(bytes, expected);
    }
    put(&mut m, PE + 8, 2, 2);
    assert_eq!(get(&mut m, EFB + 0x1000, 4), 0xff_41_41_41);
    assert_eq!(get(&mut m, DEPTH + 0x1000, 4), 0x0076_5432);
    assert_eq!(get(&mut m, EFB, 4), 0xff_00_00_00);
    registers(
        &mut m,
        &[
            (0x41, 0x10),
            (0x40, 0x10),
            (0x4f, 0x82_c3),
            (0x50, 0xc3c3),
            (0x51, 0x123456),
            (0x52, (1 << 11) | (1 << 14)),
        ],
    );
    assert_eq!(get(&mut m, EFB + 0x1000, 4), 0x82_41_41_41);
    assert_eq!(get(&mut m, DEPTH + 0x1000, 4), 0x0076_5432);
}

#[test]
fn copy_data_is_visible_to_a_later_display_list_in_the_same_block() {
    let mut m = machine(Profile::GameCube);
    fifo_setup(&mut m);
    put(&mut m, PE + 2, 2, 8);
    for (x, byte) in [0x61, 0x48, 0, 0x12, 0x34].into_iter().enumerate() {
        put(&mut m, EFB + x as u32 * 4, 4, byte << 16);
    }
    registers(
        &mut m,
        &[
            (0x4a, 7 | (3 << 10)),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 1),
            (0x53, FILTER_CENTER),
        ],
    );
    let mut commands = bp(0x52, 0x10).to_vec();
    commands.extend([0x40, 0, 0, 0xa0, 0, 0, 0, 0, 32]);
    stream(&mut m, &commands);
    at(&mut m, 48);
    assert_eq!(get(&mut m, PE + 0xe, 2), 0x1234);
    assert_eq!(pe_interrupt(&mut m), 4);
}

#[derive(Clone, Default)]
struct Display(std::rc::Rc<std::cell::RefCell<Vec<alchemii_runtime::Frame>>>);

impl Host for Display {
    fn present(&mut self, frame: alchemii_runtime::Frame) {
        self.0.borrow_mut().push(frame);
    }
}

#[test]
fn two_guest_clear_copies_display_the_previous_clear_colour_across_restore() {
    use alchemii_runtime::hw::VI;
    use sha2::{Digest, Sha256};

    const REGION: Region = Region {
        module: 0,
        section: 0,
        address: Some(0x5000),
        original: &[0x90, 0xa4, 0, 0, 0x48, 0, 0, 0],
        entries: &[0, 0, 0, 1, 0, 0, 0, 2],
        relocations: &[],
        unresolved_offset: None,
        run: translated,
    };
    static TABLE: RuntimeTable = RuntimeTable {
        version: INTERFACE_VERSION,
        regions: &[REGION],
    };
    fn setup(host: Display) -> Machine {
        let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
        m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, host);
        m.write_physical(0x5000, REGION.original).unwrap();
        m.install(&TABLE).unwrap();
        m.cpu.gpr[4] = FIFO;
        m.cpu.pc = 0x5000;
        m
    }
    fn guest(m: &mut Machine, block: &[u32]) {
        for &word in block {
            m.cpu.gpr[5] = word;
            m.cpu.pc = 0x5000;
            at(m, m.time + 1);
        }
    }
    let config = [
        (0x41, 8),
        (0x4a, 15),
        (0x4b, COPY_OUT >> 5),
        (0x4d, 1),
        (0x4f, 255),
        (0x53, FILTER_CENTER),
    ];
    let commands = config
        .into_iter()
        .flat_map(|(reg, value)| bp(reg, value))
        .collect::<Vec<_>>();
    let setup_block = fifo_words(&commands);
    let copy = fifo_words(&bp(0x52, (1 << 11) | (1 << 14)));
    for fallback in [false, true] {
        for restore in [false, true] {
            let host = Display::default();
            let mut m = setup(host.clone());
            m.force_fallback(fallback);
            fifo_setup(&mut m);
            guest(&mut m, &setup_block);
            guest(&mut m, &copy);
            assert_eq!(m.ram(COPY_OUT, 32).unwrap(), [16, 128, 16, 128].repeat(8));
            if restore {
                let state = m.save_state().unwrap();
                drop(m);
                m = setup(host.clone());
                m.restore_state(&state).unwrap();
            }
            guest(&mut m, &copy);
            assert_eq!(m.translated != 0, !fallback);
            assert_eq!(m.ram(COPY_OUT, 32).unwrap(), [82, 90, 82, 240].repeat(8));
            put(&mut m, VI + 4, 4, 10);
            put(&mut m, VI + 0x1c, 4, COPY_OUT.into());
            put(&mut m, VI + 0x48, 4, 0x0102_0000);
            put(&mut m, VI, 4, 0x0011_0005);
            at(&mut m, 2_000);
            let frames = host.0.borrow();
            let frame = frames.first().unwrap();
            assert_eq!((frame.width, frame.height), (16, 1));
            assert_eq!(
                Sha256::digest(&frame.rgb),
                Sha256::digest([255, 1, 0].repeat(16))
            );
        }
    }
}

#[test]
fn random_copy_registers_and_vertex_payloads_complete() {
    let mut m = machine(Profile::Wii);
    fifo_setup(&mut m);
    let mut prng = 0x0d12_3e57u32;
    let mut random = || {
        prng ^= prng << 13;
        prng ^= prng >> 17;
        prng ^= prng << 5;
        prng
    };
    for _ in 0..128 {
        registers(
            &mut m,
            &[
                (0x40, random()),
                (0x41, random()),
                (0x43, random()),
                (0x49, random()),
                (0x4a, random() & 0x007c1f),
                (0x4b, random()),
                (0x4d, random()),
                (0x4e, random()),
                (0x4f, random()),
                (0x50, random()),
                (0x51, random()),
                (0x53, random()),
                (0x54, random()),
                (0x52, random()),
            ],
        );
        let mut commands = vec![0x08, 0x50, 0, 0, 2, 0, 0x08, 0x70, 0, 0, 0, 9, 0xb8, 0, 1];
        for _ in 0..3 {
            commands.extend(random().to_be_bytes());
        }
        stream(&mut m, &commands);
    }
    registers(
        &mut m,
        &[
            (0x4a, 0xfffff),
            (0x4d, 0xffffff),
            (0x52, 0x10),
            (0x48, 0xf00d),
        ],
    );
    at(&mut m, 20_000);
    assert_eq!(get(&mut m, PE + 0xe, 2), 0xf00d);
}

type Attach = Box<dyn Fn(&mut Machine)>;

thread_local! {
    /// Set by the stream recorder to attach its sink in place of the fixture's renderer.
    static RECORDER: std::cell::RefCell<Option<Attach>> = const { std::cell::RefCell::new(None) };
}

/// Attach the stream recorder when it runs this fixture, returning whether it did.
fn record(m: &mut Machine) -> bool {
    RECORDER.with_borrow(|hook| hook.as_ref().map(|attach| attach(m)).is_some())
}

fn compare_or_record(m: &mut Machine) {
    if !record(m) {
        #[cfg(feature = "gpu")]
        gpu::compare_pipelines(m);
    }
}

fn pixel_address(base: u32, x: u32, y: u32) -> u32 {
    base + (y << 12) + 4 * x
}

fn read_pe(m: &mut Machine, base: u32, x: u32, y: u32) -> u64 {
    get(m, pixel_address(base, x, y), 4)
}

#[test]
fn fan_shared_edges_scissor_cull_lines_and_points() {
    let mut m = machine(Profile::GameCube);
    compare_or_record(&mut m);
    fifo_setup(&mut m);
    put(&mut m, PE + 8, 2, 2);
    let mut commands = projection(8, 8);
    bp_commands(
        &mut commands,
        &[(0x20, 1 << 12 | 1), (0x21, 4 << 12 | 4), (0x41, 0x129)],
    );
    let clockwise = rectangle(8.0, 8.0, -0.5);
    let anticlockwise = [clockwise[0], clockwise[3], clockwise[2], clockwise[1]];
    draw_command(&mut commands, 0xa0, &clockwise, None);
    stream(&mut m, &commands);
    for y in 0..8 {
        for x in 0..8 {
            let inside = (1..=4).contains(&x) && (1..=4).contains(&y);
            assert_eq!(
                read_pe(&mut m, EFB, x, y),
                if inside { 0xff_01_02_03 } else { 0xff_00_00_00 }
            );
        }
    }
    for (cull, expected) in [(1, [2, 2]), (2, [2, 3]), (3, [3, 3])] {
        registers(&mut m, &[(0, cull << 14)]);
        for (vertices, red) in [clockwise, anticlockwise].iter().zip(expected) {
            commands.clear();
            draw_command(&mut commands, 0xa0, vertices, None);
            stream(&mut m, &commands);
            assert_eq!((read_pe(&mut m, EFB, 3, 3) >> 16) & 255, red);
        }
    }

    commands.clear();
    bp_commands(
        &mut commands,
        &[
            (0x20, 0),
            (0x21, 7 << 12 | 7),
            (0x22, 12 | (12 << 8)),
            (0xe0, 255 << 12 | 8),
            (0xe1, 2 << 12 | 3),
        ],
    );
    draw_command(
        &mut commands,
        0xa8,
        &[[0.0, 6.0, -0.5], [4.0, 6.0, -0.5]],
        None,
    );
    draw_command(&mut commands, 0xb8, &[[6.0, 6.0, -0.5]], None);
    stream(&mut m, &commands);
    for y in 5..8 {
        for x in 0..8 {
            let lit = y < 7 && (x < 4 || (5..7).contains(&x));
            assert_eq!(
                read_pe(&mut m, EFB, x, y),
                if lit { 0xff_08_02_03 } else { 0xff_00_00_00 }
            );
        }
    }
}

#[test]
fn drawing_uses_all_depth_functions_and_alpha_z_order() {
    let mut m = machine(Profile::GameCube);
    compare_or_record(&mut m);
    fifo_setup(&mut m);
    put(&mut m, PE, 2, 31);
    put(&mut m, PE + 2, 2, 8);
    put(&mut m, PE + 8, 2, 2);
    stream(&mut m, &projection(8, 8));
    let mut draw = Vec::new();
    draw_command(&mut draw, 0x80, &rectangle(8.0, 8.0, -0.5), None);
    for (op, expected) in [
        (0, [false, false, false]),
        (1, [false, false, true]),
        (2, [false, true, false]),
        (3, [false, true, true]),
        (4, [true, false, false]),
        (5, [true, false, true]),
        (6, [true, true, false]),
        (7, [true, true, true]),
    ] {
        for (old, pass) in [128, 256, 512].into_iter().zip(expected) {
            put(&mut m, EFB, 4, 0);
            put(&mut m, DEPTH, 4, old);
            registers(&mut m, &[(0x40, 17 | (op << 1))]);
            stream(&mut m, &draw);
            assert_eq!(
                get(&mut m, EFB, 4),
                if pass { 0xff_01_02_03 } else { 0xff_00_00_00 }
            );
            assert_eq!(get(&mut m, DEPTH, 4), if pass { 256 } else { old });
        }
    }
    for (early, expected) in [(0, 128), (64, 256)] {
        put(&mut m, DEPTH, 4, 128);
        put(&mut m, EFB, 4, 0);
        registers(&mut m, &[(0x43, early), (0x40, 31), (0xf3, 0)]);
        stream(&mut m, &draw);
        assert_eq!(get(&mut m, DEPTH, 4), expected);
        assert_eq!(get(&mut m, EFB, 4), 0xff_00_00_00);
    }

    registers(
        &mut m,
        &[
            (0x43, 2),
            (0x40, 21),
            (0xf3, 0x3f_0000),
            (0xf4, 2),
            (0xf5, 4),
        ],
    );
    put(&mut m, DEPTH, 4, 0x0200);
    stream(&mut m, &draw);
    // With no texture, A=255. 256 + 255 + 2 = 513, equal to the stored 512 at Z16 precision.
    assert_eq!(get(&mut m, DEPTH, 4), 512);
}

const UV: [[f32; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];

#[test]
fn draw_samples_a_copy_and_observes_ram_and_palette_changes() {
    let mut m = machine(Profile::GameCube);
    compare_or_record(&mut m);
    fifo_setup(&mut m);
    put(&mut m, PE + 2, 2, 8);
    put(&mut m, PE + 8, 2, 2);
    let mut commands = projection(8, 4);
    texture_coordinates(&mut commands);
    bp_commands(
        &mut commands,
        &[
            (0x30, 7),
            (0x31, 3),
            (0x88, 1 << 20 | 3 << 10 | 7),
            (0x94, COPY_OUT >> 5),
            (0x4a, 3 << 10 | 7),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 1),
            (0x53, FILTER_CENTER),
        ],
    );
    stream(&mut m, &commands);
    for (x, r) in [0x02, 0x41, 0x80, 0xc0].into_iter().enumerate() {
        put(&mut m, pixel_address(EFB, x as u32, 0), 4, r << 16);
    }
    let mut draw = Vec::new();
    draw_command(&mut draw, 0x80, &rectangle(8.0, 4.0, -0.5), Some(&UV));
    let mut commands = bp(0x52, 0x10).to_vec();
    commands.extend(&draw);
    stream(&mut m, &commands);
    assert_eq!(read_pe(&mut m, EFB, 2, 0), 0xff_80_80_80);

    m.write_physical(COPY_OUT, &[19; 32]).unwrap();
    stream(&mut m, &draw);
    assert_eq!(read_pe(&mut m, EFB, 2, 0), 0xff_13_13_13);
    m.write_physical(COPY_OUT, &[0x11; 32]).unwrap();
    registers(
        &mut m,
        &[(0x88, 8 << 20 | 3 << 10 | 7), (0x64, 0xb000 >> 5)],
    );
    for (ia, expected) in [([64, 11], 0xff_0b_0b_0b), ([255, 111], 0xff_6f_6f_6f)] {
        m.write_physical(0xb002, &ia).unwrap();
        let mut commands = bp(0x65, 1 << 10).to_vec();
        commands.extend(&draw);
        stream(&mut m, &commands);
        assert_eq!(read_pe(&mut m, EFB, 2, 0), expected);
    }

    // Preload one split RGBA8 tile, then alter both guest-memory halves.
    m.write_physical(
        COPY_OUT,
        &[[0x81, 0x12].repeat(16), [0x34, 0x56].repeat(16)].concat(),
    )
    .unwrap();
    registers(
        &mut m,
        &[
            (0x43, 1),
            (0x41, 24),
            (0x30, 3),
            (0x88, 6 << 20 | 3 << 10 | 3),
            (0x8c, 1 << 21 | 1),
            (0x90, 0x4000),
            (0x60, COPY_OUT >> 5),
            (0x61, 1),
            (0x62, 0x4000),
            (0x63, 3 << 15 | 2),
        ],
    );
    m.write_physical(COPY_OUT, &[0; 64]).unwrap();
    stream(&mut m, &draw);
    assert_eq!(read_pe(&mut m, EFB, 2, 0), 0x82_10_34_55);
}

#[test]
#[ignore = "release throughput measurement"]
fn textured_fullscreen_four_stage_release_speed() {
    const FRAMES: usize = 96;
    let mut m = machine(Profile::GameCube);
    fifo_setup(&mut m);
    put(&mut m, PE + 8, 2, 2);
    m.write_physical(COPY_OUT, &[90; 128]).unwrap();
    let mut setup = projection(640, 480);
    texture_coordinates(&mut setup);
    bp_commands(
        &mut setup,
        &[
            (0, 3 << 10),
            (0x28, 64 | 64 << 12),
            (0x29, 64 | 64 << 12),
            (0x30, 15),
            (0x31, 7),
            (0x88, 1 << 20 | 7 << 10 | 15),
            (0x94, COPY_OUT >> 5),
            (0xc2, 0x8_f8c0),
            (0xc3, 0x8_f580),
            (0xc4, 0x8_f8c0),
            (0xc5, 0x8_f580),
            (0xc6, 0x8_f8c0),
            (0xc7, 0x8_f580),
        ],
    );
    stream(&mut m, &setup);
    let mut draw = Vec::new();
    draw_command(&mut draw, 0x80, &rectangle(640.0, 480.0, -0.5), Some(&UV));
    let words: Vec<_> = fifo_words(&draw)
        .into_iter()
        .flat_map(|word| {
            [
                0x3ca0_0000 | word >> 16,
                0x60a5_0000 | (word & 65535),
                0x90a4_0000,
            ]
        })
        .collect();
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_be_bytes()).collect();
    let start_pc = 0x5000;
    let stop_pc = start_pc + bytes.len() as u32;
    m.write_physical(start_pc, &bytes).unwrap();
    m.cpu.gpr[4] = FIFO;
    m.force_fallback(true);
    use alchemii_runtime::{
        RenderMode,
        rendering::{Command, Sink},
    };
    struct Discard;
    impl Sink for Discard {
        fn submit(&mut self, _: Command) {}
    }
    let draw = |m: &mut Machine| {
        m.cpu.pc = start_pc;
        assert_eq!(m.run_to_pc(words.len() as u64, stop_pc), Stop::Budget);
        assert_eq!(m.cpu.pc, stop_pc);
    };
    for mirror in [false, true] {
        if mirror {
            m.set_render_sink(RenderMode::Mirror, Discard);
        }
        draw(&mut m);
        let start = std::time::Instant::now();
        for _ in 0..FRAMES {
            draw(&mut m);
        }
        let seconds = start.elapsed().as_secs_f64();
        assert_eq!(read_pe(&mut m, EFB, 639, 479), 0xff_ff_ff_ff);
        assert_eq!(read_pe(&mut m, EFB, 639, 480), 0xff_00_00_00);
        println!(
            "{FRAMES} full-screen frames in {seconds:.3}s ({:.2} frames/s), hand-over enabled: {mirror}",
            FRAMES as f64 / seconds
        );
    }
}

#[test]
fn texture_wrap_linear_and_mipmap_filters() {
    let mut m = machine(Profile::GameCube);
    compare_or_record(&mut m);
    fifo_setup(&mut m);
    put(&mut m, PE + 8, 2, 2);
    let mut setup = projection(8, 4);
    texture_coordinates(&mut setup);
    bp_commands(
        &mut setup,
        &[(0x88, 1 << 20 | 3 << 10 | 3), (0x94, COPY_OUT >> 5)],
    );
    stream(&mut m, &setup);
    m.write_physical(COPY_OUT, &[10, 50, 90, 130, 0, 0, 0, 0].repeat(4))
        .unwrap();
    let vertices = rectangle(8.0, 4.0, -0.5);
    for (mode, s, expected) in [
        (0, -0.25, 10),
        (1, -0.25, 130),
        (2, -0.25, 10),
        (1, 4.75, 10),
        (2, 4.75, 130),
        (16, 1.0, 30),
        (17, 0.0, 70),
        (4, 0.0, 10),
        (8, 0.0, 10),
    ] {
        let mut draw = bp(0x80, mode).to_vec();
        draw_command(&mut draw, 0x80, &vertices, Some(&[[s, 0.5]; 4]));
        stream(&mut m, &draw);
        assert_eq!(
            (read_pe(&mut m, EFB, 0, 0) >> 16) as u8,
            expected,
            "mode {mode}, s {s}"
        );
    }
    m.write_physical(COPY_OUT, &[[10; 32], [110; 32], [210; 32]].concat())
        .unwrap();
    let uv = [[0.0, 0.0], [16.0, 0.0], [16.0, 4.0], [0.0, 4.0]];
    let bias = 240 << 9; // signed -16/32 gives -8/16.
    for (mode, lod, expected) in [
        (0, 32 << 8, 10),
        (32, 32 << 8, 110),
        (64, 32 << 8, 110),
        (64 | bias, 32 << 8, 60),
        (32 | bias, 32 << 8, 110),
        (64, 32 << 8 | 24, 160),
        (64, 6 << 8, 47),
    ] {
        let mut draw = Vec::new();
        bp_commands(&mut draw, &[(0x80, mode), (0x84, lod)]);
        draw_command(&mut draw, 0x80, &vertices, Some(&uv));
        stream(&mut m, &draw);
        assert_eq!(
            (read_pe(&mut m, EFB, 0, 0) >> 16) as u8,
            expected,
            "mode {mode}, LOD {lod}"
        );
    }
}

#[test]
fn mip_linear_lod_sixteenths() {
    let mut m = machine(Profile::GameCube);
    compare_or_record(&mut m);
    fifo_setup(&mut m);
    put(&mut m, PE + 8, 2, 2);

    // I8 is tiled in 8 × 4 blocks. Both levels store a horizontal ramp,
    // with mip 1 brighter by 96 at every sampled position.
    let mut image = Vec::new();
    for _ in 0..2 {
        for block_x in [0, 8] {
            for _ in 0..4 {
                image.extend((block_x..block_x + 8).map(|x| 16 + 8 * (x / 2)));
            }
        }
    }
    for _ in 0..4 {
        image.extend((0..8).map(|x| 112 + 8 * x));
    }
    m.write_physical(COPY_OUT, &image).unwrap();
    let mut setup = projection(8, 4);
    texture_coordinates(&mut setup);
    bp_commands(
        &mut setup,
        &[
            (0x88, 1 << 20 | 7 << 10 | 15),
            (0x94, COPY_OUT >> 5),
            (0x84, 16 << 8),
        ],
    );
    stream(&mut m, &setup);

    let vertices = rectangle(8.0, 4.0, -0.5);
    let uv = [[0.25, 0.5], [16.25, 0.5], [16.25, 0.5], [0.25, 0.5]];
    for lod in 1..=16u8 {
        // The slope is exactly 2 texels/pixel. Use odd signed 1/32 biases
        // so rounding the bias down reaches each 1/16 boundary.
        let bias = 2 * (i32::from(lod) - 16) + 1;
        let mut draw = bp(0x80, 64 | (u32::from(bias as u8) << 9)).to_vec();
        draw_command(&mut draw, 0x80, &vertices, Some(&uv));
        stream(&mut m, &draw);
        for x in [0, 2, 5] {
            let expected = 16 + 8 * x as u8 + 6 * lod;
            assert_eq!((read_pe(&mut m, EFB, x, 0) >> 16) as u8, expected);
        }
    }

    let mip_nearest = 1 << 5;
    let mip_linear = 2 << 5;
    let mag_linear = 1 << 4;
    let mag_uv = [[1.75, 0.5], [5.75, 0.5], [5.75, 0.5], [1.75, 0.5]];
    let mut below_two = uv;
    for vertex in [1, 2] {
        below_two[vertex][0] -= 1.0 / 32768.0;
    }
    for (label, mode, bias, min_lod, max_lod, coords, expected) in [
        ("mip-nearest below half", mip_nearest, -18, 0, 16, uv, 16),
        ("mip-nearest at half", mip_nearest, -16, 0, 16, uv, 112),
        ("mip-nearest above half", mip_nearest, -14, 0, 16, uv, 112),
        (
            "negative LOD after bias",
            mip_linear | mag_linear,
            16,
            0,
            16,
            mag_uv,
            20,
        ),
        (
            "zero LOD after bias",
            mip_linear | mag_linear,
            32,
            0,
            16,
            mag_uv,
            20,
        ),
        ("MIN LOD clamp", mip_linear, -32, 6, 16, uv, 52),
        ("MAX LOD clamp", mip_linear, 0, 0, 10, uv, 76),
        ("slope just below two", mip_linear, 0, 0, 16, below_two, 106),
    ] {
        let mut draw = Vec::new();
        bp_commands(
            &mut draw,
            &[
                (0x80, mode | (u32::from(bias as u8) << 9)),
                (0x84, (max_lod << 8) | min_lod),
            ],
        );
        draw_command(&mut draw, 0x80, &vertices, Some(&coords));
        stream(&mut m, &draw);
        assert_eq!(
            (read_pe(&mut m, EFB, 0, 0) >> 16) as u8,
            expected,
            "{label}"
        );
    }
}

#[test]
fn indirect_map_offsets_a_texture_and_feeds_bump_colour() {
    let mut m = machine(Profile::GameCube);
    compare_or_record(&mut m);
    fifo_setup(&mut m);
    put(&mut m, PE + 8, 2, 2);
    m.write_physical(COPY_OUT, &[10, 50, 90, 130, 0, 0, 0, 0].repeat(4))
        .unwrap();
    m.write_physical(
        COPY_OUT + 32,
        &[[0x0e, 0x11].repeat(16), [0x24, 0x98].repeat(16)].concat(),
    )
    .unwrap();
    let mut commands = projection(8, 4);
    texture_coordinates(&mut commands);
    bp_commands(
        &mut commands,
        &[
            (0, 1 << 16),
            (0x27, 1),
            (0x10, 1 << 9 | 1 << 7),
            (0x06, 1 << 22 | 128),
            (0x07, 0),
            (0x08, 1 << 22),
            (0x88, 1 << 20 | 3 << 10 | 3),
            (0x94, COPY_OUT >> 5),
            (0x89, 6 << 20 | 3 << 10 | 3),
            (0x95, (COPY_OUT + 32) >> 5),
        ],
    );
    let mut draw = Vec::new();
    draw_command(
        &mut draw,
        0x80,
        &rectangle(8.0, 4.0, -0.5),
        Some(&[[0.0, 0.0]; 4]),
    );
    commands.extend(&draw);
    stream(&mut m, &commands);
    // ds = 128 * 14 >> 3 = 224 fixed units, or 1.75 texels.
    assert_eq!(get(&mut m, EFB, 4), 0xff32_3232);
    registers(&mut m, &[(0x28, 5 << 7), (0xc0, 0x8_fffa)]);
    stream(&mut m, &draw);
    assert_eq!(get(&mut m, EFB, 4), 0xff_08_08_08);
}

#[test]
fn guest_draws_lit_paletted_triangles_with_blend_and_depth_then_displays() {
    use sha2::{Digest, Sha256};

    const START: u32 = 0x8000_3100;
    let (code, checkpoint) = guest::program();
    // Bind the authored program to native instruction implementations as well as to fallback.
    fn native(m: &mut Machine, instruction: u32, due: u64) {
        let word = instruction;
        let source = ((word >> 21) & 31) as usize;
        let base = ((word >> 16) & 31) as usize;
        let immediate = u32::from(word as u16);
        let rt = source;
        m.compiled_instruction(due, word, |m| {
            match word >> 26 {
                15 => m.cpu.gpr[rt] = immediate << 16,
                24 => m.cpu.gpr[base] = m.cpu.gpr[source] | immediate,
                36 | 44 => m.store(Store {
                    access: Access {
                        address: m.cpu.gpr[base],
                        width: if word >> 26 == 36 { 4 } else { 2 },
                    },
                    value: u64::from(m.cpu.gpr[source]),
                })?,
                18 => return Ok(()),
                _ => unreachable!("invalid fixture instruction"),
            }
            m.cpu.pc += 4;
            Ok(())
        });
    }
    let original = Box::leak(
        code.iter()
            .flat_map(|i| i.to_be_bytes())
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    let entries = Box::leak(
        code.iter()
            .flat_map(|i| i.to_be_bytes())
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    let table = Box::leak(Box::new(RuntimeTable {
        version: INTERFACE_VERSION,
        regions: Box::leak(Box::new([Region {
            module: 0,
            section: 0,
            address: Some(START),
            original,
            entries,
            relocations: &[],
            unresolved_offset: None,
            run: native,
        }])),
    }));
    let setup = |host| {
        let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
        m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, host);
        m.write_physical(START & 0x1fff_ffff, original).unwrap();
        m.map_boot_memory();
        m.cpu.msr = alchemii_runtime::ppc::MSR_IR | alchemii_runtime::ppc::MSR_DR;
        m.cpu.pc = START;
        m.install(table).unwrap();
        m
    };
    let expected_rgb = guest::expected_rgb();
    for fallback in [false, true] {
        for restore in [false, true] {
            let host = Display::default();
            let mut m = setup(host.clone());
            m.force_fallback(fallback);
            at(&mut m, checkpoint);
            assert_eq!(read_pe(&mut m, EFB | 0xc000_0000, 0, 0), 0xff_20_20_20);
            assert_eq!(read_pe(&mut m, DEPTH | 0xc000_0000, 0, 0), 256);
            if restore {
                let save = m.save_state().unwrap();
                m = setup(host.clone());
                m.restore_state(&save).unwrap();
            }
            at(&mut m, 10_000);
            assert_eq!(m.translated != 0, !fallback);
            assert_eq!(m.fallback != 0, fallback);
            assert_eq!(read_pe(&mut m, EFB | 0xc000_0000, 7, 0), 0xff_20_20_20);
            assert_eq!(read_pe(&mut m, EFB | 0xc000_0000, 8, 0), 0xff_00_00_00);
            assert_eq!(read_pe(&mut m, DEPTH | 0xc000_0000, 7, 0), 256);
            let frames = host.0.borrow();
            let frame = frames.first().unwrap();
            assert_eq!((frame.width, frame.height), (16, 1));
            assert_eq!(Sha256::digest(&frame.rgb), Sha256::digest(&expected_rgb));
            assert!(frames.iter().all(|frame| frame.rgb == expected_rgb));
        }
    }
}

#[test]
fn random_pixel_and_texture_registers_drive_visible_primitives_to_completion() {
    let mut m = machine(Profile::GameCube);
    record(&mut m);
    fifo_setup(&mut m);
    let mut commands = projection(8, 8);
    texture_coordinates(&mut commands);
    stream(&mut m, &commands);
    let mut seed = 0xb8fe_62d9u32;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for _ in 0..128 {
        commands.clear();
        bp_commands(
            &mut commands,
            &[
                (0, random() & 0x3_0c00),
                (0x22, random()),
                (0x40, random()),
                (0x41, random()),
                (0x42, random()),
                (0x43, random()),
                (0x10, random()),
                (0x11, random()),
                (0x12, random()),
                (0x13, random()),
                (0x06, random()),
                (0x07, random()),
                (0x08, random()),
                (0x28, random() | 64),
                (0x29, random() | 64),
                (0x30, random()),
                (0x31, random()),
                (0x80, random()),
                (0x84, random()),
                (0x88, random() & 0x00f0_1c07),
                (0x89, random() & 0x00f0_1c07),
                (0x8c, random()),
                (0x90, random()),
                (0x94, random()),
                (0x98, random()),
                (0xc0, random()),
                (0xc1, random()),
                (0xe0, random()),
                (0xe1, random()),
                (0xf3, random()),
                (0xf4, random()),
                (0xf5, random()),
                (0xf6, random()),
            ],
        );
        let uv: [[f32; 2]; 4] =
            std::array::from_fn(|_| [f32::from_bits(random()), f32::from_bits(random())]);
        draw_command(&mut commands, 0x80, &rectangle(8.0, 8.0, -0.5), Some(&uv));
        stream(&mut m, &commands);
    }
    registers(&mut m, &[(0x48, 0xabcd)]);
    at(&mut m, 100_000);
    assert_eq!(get(&mut m, PE + 0xe, 2), 0xabcd);
}

#[test]
fn wii_palette_and_preload_sources_reach_mem2() {
    let mut m = machine(Profile::Wii);
    fifo_setup(&mut m);
    put(&mut m, PE + 8, 2, 2);
    let mut commands = projection(8, 4);
    texture_coordinates(&mut commands);
    m.write_physical(0x1000_0000, &[0x11; 32]).unwrap();
    m.write_physical(0x1000_0022, &[0xff, 0xc6]).unwrap();
    bp_commands(
        &mut commands,
        &[
            (0x60, 0x80_0000),
            (0x61, 0),
            (0x63, 1),
            (0x64, 0x80_0001),
            (0x65, 1 << 10),
            (0x88, 8 << 20),
            (0x8c, 1 << 21),
        ],
    );
    draw_command(
        &mut commands,
        0x80,
        &rectangle(8.0, 4.0, -0.5),
        Some(&[[0.0; 2]; 4]),
    );
    stream(&mut m, &commands);
    assert_eq!(get(&mut m, EFB, 4), 0xff_c6_c6_c6);
}

#[test]
#[ignore = "release throughput measurement"]
fn arithmetic_fallback_release_speed() {
    const INSTRUCTIONS: u64 = 120_000_000;
    let mut m = machine(Profile::GameCube);
    let words = [
        0x38c6_0001u32, // addi r6, r6, 1
        0x1ce6_0003,    // mulli r7, r6, 3
        0x68e7_0049,    // xori r7, r7, 73
        0x4bff_fff4,    // b -12
    ];
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_be_bytes()).collect();
    m.write_physical(0x4000, &bytes).unwrap();
    m.map_boot_memory();
    m.cpu.msr = 0x30;
    m.cpu.pc = 0x8000_4000;
    m.force_fallback(true);
    let start = std::time::Instant::now();
    assert_eq!(m.run(INSTRUCTIONS), Stop::Budget);
    let seconds = start.elapsed().as_secs_f64();
    assert_eq!(m.fallback, INSTRUCTIONS);
    assert_eq!(u64::from(m.cpu.gpr[6]), INSTRUCTIONS / 4);
    assert_eq!(m.translated, 0);
    println!(
        "{INSTRUCTIONS} fallback instructions in {seconds:.3}s ({:.2} M instructions/s)",
        INSTRUCTIONS as f64 / seconds / 1_000_000.0,
    );
}

#[test]
fn vi_defers_owned_interlaced_fields_only_in_external_mode() {
    use alchemii_render::{Command, Present, Sink, decode_yuyv};
    use alchemii_runtime::{Frame, RenderMode, hw::VI};
    use std::{cell::RefCell, rc::Rc};

    #[derive(Clone, Default)]
    struct Frames(Rc<RefCell<Vec<Frame>>>);
    impl Host for Frames {
        fn present(&mut self, frame: Frame) {
            self.0.borrow_mut().push(frame);
        }
    }

    #[derive(Clone, Default)]
    struct Presents(Rc<RefCell<Vec<Present>>>);
    impl Sink for Presents {
        fn submit(&mut self, command: Command) {
            if let Command::Present(present) = command {
                self.0.borrow_mut().push(present);
            }
        }
    }

    let pixels: Vec<_> = (0..128).map(|i| (i * 37) as u8).collect();
    let run = |mode| {
        let host = Frames::default();
        let sink = Presents::default();
        let mut m = machine(Profile::GameCube);
        m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, host.clone());
        if let Some(mode) = mode {
            m.set_render_sink(mode, sink.clone());
        }
        m.write_physical(0x8000, &pixels).unwrap();
        put(&mut m, VI + 0x1c, 4, 0x1000_0400);
        put(&mut m, VI + 0x24, 4, 0x0401);
        put(&mut m, VI + 0x48, 4, 0x0102_0000);
        put(&mut m, VI + 4, 4, 4);
        put(&mut m, VI + 0xc, 4, 0x0002_0001);
        put(&mut m, VI + 0x10, 4, 0x0002_0001);
        put(&mut m, VI, 4, 0x0021_0003);
        while m.time < 2700 {
            assert_eq!(m.run(2700 - m.time), Stop::Budget);
        }
        m.write_physical(0x8000, &[0; 128]).unwrap();
        (host.0.take(), sink.0.take())
    };

    let (software, no_sink) = run(None);
    let (mirror, mirrored) = run(Some(RenderMode::Mirror));
    let (external_host, external) = run(Some(RenderMode::External));
    assert!(no_sink.is_empty() && external_host.is_empty());
    assert_eq!(software.len(), 2);
    assert_eq!(mirror.len(), 2);
    assert_eq!(mirrored.len(), 2);
    assert_eq!(external.len(), 2);
    for (index, deferred) in external.iter().enumerate() {
        let direct = &software[index];
        let frame = &deferred.frame;
        assert_eq!((frame.width, frame.height), (16, 2));
        assert!(frame.interlaced);
        assert_eq!(frame.even, index == 1);
        assert_eq!(
            (frame.number, frame.time, frame.field_cycles),
            (direct.number, direct.time, direct.field_cycles)
        );
        let start = index * 32;
        let yuyv = deferred.yuyv.as_deref().expect("deferred XFB bytes");
        assert_eq!(deferred.stride, 64);
        assert_eq!(yuyv, &pixels[start..start + 96]);
        assert!(frame.rgb.is_empty());
        assert_eq!(
            decode_yuyv(yuyv, frame.width, frame.height, deferred.stride as usize).unwrap(),
            direct.rgb
        );
        assert_eq!(mirror[index].rgb, direct.rgb);
        assert_eq!(mirrored[index].frame.rgb, direct.rgb);
        assert!(mirrored[index].yuyv.is_none());
    }
}

#[test]
fn render_packets_own_draw_inputs_and_follow_copy_clear_order() {
    use alchemii_runtime::{
        RenderMode,
        rendering::{Command, Sink},
    };
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    struct Capture(Rc<RefCell<Vec<Command>>>);
    impl Sink for Capture {
        fn submit(&mut self, command: Command) {
            self.0.borrow_mut().push(command);
        }
    }

    let mut m = machine(Profile::GameCube);
    let captured = Rc::new(RefCell::new(Vec::new()));
    m.set_render_sink(RenderMode::Mirror, Capture(Rc::clone(&captured)));
    fifo_setup(&mut m);
    let mut setup = projection(8, 4);
    texture_coordinates(&mut setup);
    bp_commands(
        &mut setup,
        &[
            (0x28, 64),
            (0x88, 1 << 20 | 3 << 10 | 7),
            (0x94, COPY_OUT >> 5),
            (0x4a, 3 << 10 | 7),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 1),
            (0x53, FILTER_CENTER),
        ],
    );
    stream(&mut m, &setup);
    m.write_physical(COPY_OUT, &[19; 32]).unwrap();
    let mut draw = Vec::new();
    draw_command(&mut draw, 0x80, &rectangle(8.0, 4.0, -0.5), Some(&UV));
    stream(&mut m, &draw);
    stream(&mut m, &draw);
    // Exercise the guest store path, rather than only writes through write_physical.
    put(&mut m, COPY_OUT, 1, 42);
    stream(&mut m, &draw);
    registers(&mut m, &[(0x52, (1 << 11) | copy_format(1))]);
    stream(&mut m, &draw);

    let packets = captured.borrow();
    let [
        Command::Draw(first),
        Command::Draw(same),
        Command::Draw(updated),
        Command::Copy(copy),
        Command::Clear(_),
        Command::Draw(copied),
    ] = packets.as_slice()
    else {
        panic!("unexpected stream of {} packets", packets.len());
    };
    let first = first.images[0].as_ref().unwrap();
    let updated = updated.images[0].as_ref().unwrap();
    assert!(Arc::ptr_eq(first, same.images[0].as_ref().unwrap()));
    assert_eq!(first.levels[0], [19; 32]);
    assert_eq!(updated.levels[0][0], 42);
    assert_eq!(copy.range, copied.images[0].as_ref().unwrap().source);
    assert_eq!(
        copied.images[0].as_ref().unwrap().levels[0],
        m.ram(COPY_OUT, 32).unwrap()
    );
}

#[cfg(feature = "gpu")]
#[path = "graphics/gpu.rs"]
mod gpu;
#[cfg(feature = "desktop")]
#[path = "graphics/streams.rs"]
mod streams;

#[test]
fn a_guest_load_requests_texture_copy_and_uses_completed_bytes() {
    use alchemii_runtime::{
        RenderMode,
        rendering::{Command, CopyPixels, Range, Sink},
    };

    struct Resolve(Option<Range>, usize);
    impl Sink for Resolve {
        fn submit(&mut self, command: Command) {
            if let Command::Copy(copy) = command {
                self.0 = copy.range;
            }
        }
        fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
            assert_eq!(Some(range), self.0);
            self.1 += 1;
            (self.1 > 1).then(|| CopyPixels {
                size: [8, 4],
                rgba: vec![71; 8 * 4 * 4],
            })
        }
    }

    let mut m = machine(Profile::GameCube);
    m.set_render_sink(RenderMode::External, Resolve(None, 0));
    fifo_setup(&mut m);
    m.write_physical(COPY_OUT, &[42; 32]).unwrap();
    registers(
        &mut m,
        &[
            (0x4a, 7 | (3 << 10)),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 1),
            (0x52, copy_format(1)),
        ],
    );
    assert_eq!(get(&mut m, COPY_OUT, 1), 42);
    assert_eq!(get(&mut m, COPY_OUT, 1), 71);
    assert_eq!(m.ram(COPY_OUT, 32).unwrap(), &[71; 32]);

    registers(&mut m, &[(0x52, copy_format(1))]);
    put(&mut m, COPY_OUT, 1, 91);
    assert_eq!(get(&mut m, COPY_OUT, 1), 91);
    assert_eq!(get(&mut m, COPY_OUT + 1, 1), 71);

    m.set_render_sink(RenderMode::External, Resolve(None, 0));
    issue_copy(&mut m, COPY_OUT);
    put(&mut m, COPY_OUT, 1, 92); // The sink declines this first readback.
    assert_eq!(get(&mut m, COPY_OUT + 1, 1), 71);
    assert_eq!(get(&mut m, COPY_OUT, 1), 92);
}

type CapturedDraws = std::rc::Rc<std::cell::RefCell<Vec<alchemii_runtime::rendering::Draw>>>;

struct GxCopyReadback {
    copies: Vec<(alchemii_runtime::rendering::Range, [usize; 2], [u8; 32])>,
    responses: std::collections::VecDeque<[u8; 32]>,
    retained_textures: bool,
    draws: CapturedDraws,
}

impl alchemii_runtime::rendering::Sink for GxCopyReadback {
    fn submit(&mut self, command: alchemii_runtime::rendering::Command) {
        use alchemii_runtime::rendering::Command;
        match command {
            Command::Copy(copy) => {
                let size = [copy.rect.width as usize, copy.rect.height as usize];
                // A copy of an unknown format has no range.
                if let Some(range) = copy.range {
                    self.copies
                        .push((range, size, self.responses.pop_front().unwrap()));
                }
            }
            Command::Draw(draw) => self.draws.borrow_mut().push(*draw),
            _ => {}
        }
    }

    fn samples_retained_textures(&self) -> bool {
        self.retained_textures
    }

    fn samples_retained_mips(&self) -> bool {
        self.retained_textures
    }

    fn retains_overlapping_copies(&self, _: [u32; 2]) -> bool {
        self.retained_textures
    }

    fn samples_cropped_retained_textures(&self, _: [u32; 2]) -> bool {
        self.retained_textures
    }

    fn read_copy(
        &mut self,
        range: alchemii_runtime::rendering::Range,
    ) -> Option<alchemii_runtime::rendering::CopyPixels> {
        let index = self.copies.iter().position(|copy| copy.0 == range).unwrap();
        let (_, size, bytes) = self.copies.remove(index);
        Some(alchemii_runtime::rendering::CopyPixels {
            size,
            rgba: bytes
                .into_iter()
                .cycle()
                .take(size[0] * size[1])
                .flat_map(|byte| [byte; 4])
                .collect(),
        })
    }
}

fn gx_copy_machine(
    responses: impl IntoIterator<Item = [u8; 32]>,
    retained_textures: bool,
) -> (Machine, CapturedDraws) {
    let mut m = machine(Profile::GameCube);
    let draws = std::rc::Rc::default();
    m.set_render_sink(
        alchemii_runtime::RenderMode::External,
        GxCopyReadback {
            copies: Vec::new(),
            responses: responses.into_iter().collect(),
            retained_textures,
            draws: std::rc::Rc::clone(&draws),
        },
    );
    fifo_setup(&mut m);
    (m, draws)
}

fn gx_copy_commands(out: &mut Vec<u8>) {
    bp_commands(
        out,
        &[
            (0x4a, 7 | (3 << 10)),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 1),
            (0x52, copy_format(1)),
        ],
    );
}

#[test]
fn indexed_vertex_reads_copy_issued_in_the_same_fifo_block() {
    let (mut m, draws) = gx_copy_machine([[71; 32]], false);
    m.write_physical(COPY_OUT, &[42; 32]).unwrap();
    let mut setup = Vec::new();
    guest::cp_command(&mut setup, 0x50, 2 << 9); // Eight-bit position index.
    guest::cp_command(&mut setup, 0xa0, COPY_OUT);
    guest::cp_command(&mut setup, 0xb0, 2);
    stream(&mut m, &setup);

    let mut commands = Vec::new();
    gx_copy_commands(&mut commands);
    commands.extend([0xb8, 0, 1, 0]); // One point, position index zero.
    stream(&mut m, &commands);

    assert_eq!(draws.borrow()[0].vertices[0].position, [71.0, 71.0, 0.0]);
    assert_eq!(m.ram(COPY_OUT, 32).unwrap(), &[71; 32]);
}

#[test]
fn cached_display_list_reads_copy_before_comparing_its_snapshot() {
    let mut copied = [0; 32];
    copied[..5].copy_from_slice(&[0xb8, 0, 1, 71, 19]);
    let (mut m, draws) = gx_copy_machine([copied], false);
    m.write_physical(COPY_OUT, &[0; 32]).unwrap();

    let mut setup = Vec::new();
    guest::cp_command(&mut setup, 0x50, 1 << 9); // Direct position.
    stream(&mut m, &setup);
    let mut list = vec![0x40];
    list.extend(COPY_OUT.to_be_bytes());
    list.extend(32u32.to_be_bytes());
    stream(&mut m, &list);
    assert!(draws.borrow().is_empty());

    let mut commands = Vec::new();
    gx_copy_commands(&mut commands);
    commands.extend(list);
    stream(&mut m, &commands);
    assert_eq!(draws.borrow()[0].vertices[0].position, [71.0, 19.0, 0.0]);
}

#[test]
fn indexed_xf_load_reads_copy_issued_in_the_same_fifo_block() {
    let (mut m, draws) = gx_copy_machine([[71; 32]], false);
    m.write_physical(COPY_OUT, &[42; 32]).unwrap();
    let mut setup = Vec::new();
    guest::cp_command(&mut setup, 0xac, COPY_OUT);
    stream(&mut m, &setup);

    let mut commands = Vec::new();
    gx_copy_commands(&mut commands);
    commands.extend([0x20, 0, 0, 0, 8]); // XF array A, index zero, one word at 8.
    commands.extend([0xb8, 0, 1]); // Capture the XF state in a draw.
    stream(&mut m, &commands);

    assert_eq!(draws.borrow()[0].state.xf(8), 0x4747_4747);
}

#[test]
fn fifo_block_reads_pending_copy_at_its_read_pointer() {
    let mut copied = [0; 32];
    copied[..3].copy_from_slice(&[0xb8, 0, 1]);
    let (mut m, draws) = gx_copy_machine([copied], false);
    m.write_physical(COPY_OUT, &[0; 32]).unwrap();
    let mut commands = Vec::new();
    gx_copy_commands(&mut commands);
    stream(&mut m, &commands);

    cp(&mut m, 0x38, COPY_OUT);
    cp(&mut m, 0x30, 32);
    assert_eq!(draws.borrow()[0].vertices.len(), 1);
}

#[test]
fn texture_capture_and_tmem_preload_read_pending_copies() {
    for preloaded in [false, true] {
        let (mut m, draws) = gx_copy_machine([[71; 32]], false);
        m.write_physical(COPY_OUT, &[42; 32]).unwrap();
        registers(
            &mut m,
            &[
                (0x28, 64),
                (0x88, 1 << 20 | 3 << 10 | 7),
                (0x8c, u32::from(preloaded) << 21),
                (0x94, COPY_OUT >> 5),
                (0x60, COPY_OUT >> 5),
            ],
        );
        let mut commands = Vec::new();
        gx_copy_commands(&mut commands);
        if preloaded {
            commands.extend(bp(0x63, 1));
        }
        commands.extend([0xb8, 0, 1]);
        stream(&mut m, &commands);

        let draws = draws.borrow();
        let image = draws[0].images[0].as_ref().unwrap();
        assert_eq!(image.levels[0], [71; 32]);
        assert_eq!(image.source.is_none(), preloaded);
    }
}

#[test]
fn lookup_table_load_reads_pending_copy() {
    let (mut m, draws) = gx_copy_machine([[71; 32]], false);
    m.write_physical(COPY_OUT, &[42; 32]).unwrap();
    registers(
        &mut m,
        &[
            (0x28, 64),
            (0x88, 8 << 20 | 7 << 10 | 7),
            (0x64, COPY_OUT >> 5),
        ],
    );
    let mut commands = Vec::new();
    gx_copy_commands(&mut commands);
    commands.extend(bp(0x65, 1 << 10));
    commands.extend([0xb8, 0, 1]);
    stream(&mut m, &commands);

    let draws = draws.borrow();
    let image = draws[0].images[0].as_ref().unwrap();
    assert_eq!(image.palette.as_ref().unwrap().bytes, [71; 32]);
}

#[test]
fn compatible_texture_stays_on_the_gpu_until_ram_is_read() {
    let (mut m, draws) = gx_copy_machine([[71; 32]], true);
    m.write_physical(COPY_OUT, &[42; 32]).unwrap();
    registers(
        &mut m,
        &[
            (0x28, 64),
            (0x88, 1 << 20 | 3 << 10 | 7),
            (0x94, COPY_OUT >> 5),
        ],
    );
    let mut commands = Vec::new();
    gx_copy_commands(&mut commands);
    commands.extend([0xb8, 0, 1]);
    stream(&mut m, &commands);

    let draws = draws.borrow();
    let image = draws[0].images[0].as_ref().unwrap();
    assert_eq!(image.source.unwrap().address, COPY_OUT);
    assert_eq!(image.levels[0], [42; 32]);
    assert_eq!(m.ram(COPY_OUT, 32).unwrap(), &[71; 32]);
}

#[test]
fn cropped_ia8_and_rgba8_draw_preserves_the_pending_copy_for_ram_reads() {
    for (format, bytes, stride) in [(3, 128, 2), (6, 256, 4)] {
        for retained in [true, false] {
            let (mut m, draws) = gx_copy_machine([[71; 32]], retained);
            m.write_physical(COPY_OUT, &[42; 256]).unwrap();
            registers(
                &mut m,
                &[
                    (0x28, 64),
                    (0x88, format << 20 | 4 << 10 | 7),
                    (0x94, COPY_OUT >> 5),
                ],
            );
            let mut commands = Vec::new();
            bp_commands(
                &mut commands,
                &[
                    (0x4a, 7 | (5 << 10)),
                    (0x4b, COPY_OUT >> 5),
                    (0x4d, stride),
                    (0x52, copy_format(format)),
                ],
            );
            commands.extend([0xb8, 0, 1]);
            stream(&mut m, &commands);

            let draws = draws.borrow();
            let image = draws[0].images[0].as_ref().unwrap();
            assert_eq!(image.size, [8, 5]);
            assert_eq!(image.source.unwrap().bytes, bytes);
            assert_eq!(image.levels[0], vec![if retained { 42 } else { 71 }; bytes]);
            assert_eq!(m.ram(COPY_OUT, bytes).unwrap(), vec![71; bytes]);
        }
    }
}

#[test]
fn a_swapped_depth_copy_replaces_older_copies_and_is_sampled_without_a_read_back() {
    let (mut m, draws) = gx_copy_machine([[83; 32], [95; 32], [71; 32]], true);
    m.write_physical(COPY_OUT, &[42; 128]).unwrap();
    registers(
        &mut m,
        &[
            (0x28, 64),
            (0x88, 3 << 20 | 7 << 10 | 7),
            (0x94, COPY_OUT >> 5),
        ],
    );
    let mut commands = Vec::new();
    bp_commands(
        &mut commands,
        &[
            // Two RGBA8 tiles, one after the other.
            (0x4a, 3 | (3 << 10)),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 2),
            (0x52, copy_format(6)),
            (0x4b, (COPY_OUT + 64) >> 5),
            (0x52, copy_format(6)),
            // The depth copy covers both.
            (0x43, 3),
            (0x4a, 7 | (7 << 10)),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 2),
            (0x52, copy_format(11)),
        ],
    );
    commands.extend([0xb8, 0, 1]);
    stream(&mut m, &commands);

    let draws = draws.borrow();
    let image = draws[0].images[0].as_ref().unwrap();
    let source = image.source.unwrap();
    assert_eq!((source.address, source.bytes), (COPY_OUT, 128));
    // Bytes from before all three copies: nothing was read back for the draw.
    assert_eq!(image.levels[0], [42; 128]);
    // The older copies are gone: a later read finds only the depth copy.
    assert_eq!(m.ram(COPY_OUT, 128).unwrap(), &[71; 128]);
}

#[test]
fn a_texture_copy_of_an_unknown_format_is_logged_once_and_counted() {
    for external in [false, true] {
        let mut m = if external {
            gx_copy_machine([], true).0
        } else {
            machine(Profile::GameCube)
        };
        let host = CopyDmaHost::default();
        m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, host.clone());
        fifo_setup(&mut m);
        registers(&mut m, &[(0x4b, COPY_OUT >> 5), (0x4d, 1)]);
        for (pixels, code) in [(0, 13), (0, 13), (3, 4), (3, 4)] {
            registers(&mut m, &[(0x43, pixels), (0x52, copy_format(code))]);
        }
        if !external {
            // Known formats, and a frame copy, which has no texture format.
            registers(&mut m, &[(0x52, copy_format(11)), (0x43, 0)]);
            registers(&mut m, &[(0x52, copy_format(4))]);
            registers(&mut m, &[(0x52, (1 << 14) | copy_format(13))]);
        }
        assert_eq!(
            *host.lines.borrow(),
            [
                "graphics: texture copy left out, unknown format: colour 13",
                "graphics: texture copy left out, unknown format: depth 4",
            ]
        );
        let state = m.save_state().unwrap();
        let metadata_len = u32::from_be_bytes(state[8..12].try_into().unwrap()) as usize;
        let metadata: serde_json::Value =
            serde_json::from_slice(&state[12..12 + metadata_len]).unwrap();
        assert_eq!(
            metadata["hardware"]["graphics"]["counts"]["unknown_copy_formats"],
            serde_json::json!({"colour 13": 2, "depth 4": 2})
        );
    }
}

#[test]
fn retained_mips_need_a_matching_copy_for_every_level() {
    for rewrite in [false, true] {
        let (mut m, draws) = gx_copy_machine([[71; 32], [83; 32]], true);
        m.write_physical(COPY_OUT, &[42; 160]).unwrap();
        registers(
            &mut m,
            &[
                (0x28, 64),
                (0x80, 1 << 5),
                (0x84, 16 << 8),
                (0x88, 5 << 20 | 7 << 10 | 7),
                (0x94, COPY_OUT >> 5),
                (0x4a, 7 | (7 << 10)),
                (0x4b, COPY_OUT >> 5),
                (0x4d, 2),
                (0x52, copy_format(5)),
                (0x4a, 3 | (3 << 10)),
                (0x4b, (COPY_OUT + 128) >> 5),
                (0x4d, 1),
                (0x52, copy_format(5)),
            ],
        );
        if rewrite {
            put(&mut m, COPY_OUT + 128, 1, 95);
        }
        stream(&mut m, &[0xb8, 0, 1]);
        let draws = draws.borrow();
        let image = draws[0].images[0].as_ref().unwrap();
        if rewrite {
            assert!(image.retained_mips.is_none());
            assert_eq!(image.levels[1][0], 95);
        } else {
            let mips = image.retained_mips.as_ref().unwrap();
            assert_eq!(mips.len(), 2);
            assert_eq!(image.source, Some(mips[0]));
            assert_eq!(mips[1].address, COPY_OUT + 128);
            assert_ne!(mips[0].generation, mips[1].generation);
            assert_eq!(image.levels[0], [42; 128]);
            assert_eq!(image.levels[1], [42; 32]);
        }
    }
}

#[test]
fn indexed_xf_reads_both_copies_after_a_partial_overwrite() {
    let (mut m, draws) = gx_copy_machine([[71; 32], [83; 32]], false);
    m.write_physical(COPY_OUT, &[42; 64]).unwrap();
    let mut setup = Vec::new();
    guest::cp_command(&mut setup, 0xac, COPY_OUT);
    stream(&mut m, &setup);

    registers(
        &mut m,
        &[
            (0x4a, 15 | (3 << 10)), // One row of two I8 tiles.
            (0x4b, COPY_OUT >> 5),
            (0x4d, 2),
            (0x52, copy_format(1)),
        ],
    );
    let mut commands = Vec::new();
    bp_commands(
        &mut commands,
        &[
            (0x4a, 7 | (3 << 10)),
            (0x4b, (COPY_OUT + 32) >> 5),
            (0x4d, 1),
            (0x52, copy_format(1)),
        ],
    );
    commands.extend([0x20, 0, 0, 0xf0, 0]); // 16 words from XF array A.
    commands.extend([0xb8, 0, 1]);
    stream(&mut m, &commands);

    let draws = draws.borrow();
    assert_eq!(draws[0].state.xf(7), 0x4747_4747);
    assert_eq!(draws[0].state.xf(8), 0x5353_5353);
}

#[test]
fn texture_key_capture_tracks_guest_mips_tlut_and_preloads() {
    use alchemii_runtime::{
        RenderMode,
        rendering::{Command, Sink},
    };
    use std::{cell::RefCell, rc::Rc};

    struct Capture(CapturedDraws);

    impl Sink for Capture {
        fn submit(&mut self, command: Command) {
            if let Command::Draw(draw) = command {
                self.0.borrow_mut().push(*draw);
            }
        }

        fn captures_texture_keys(&self) -> bool {
            true
        }
    }

    const IMAGE: u32 = 0xa000;
    const RELOCATED: u32 = 0xa100;
    const TLUT: u32 = 0xa200;
    let mut m = machine(Profile::GameCube);
    let draws = Rc::<RefCell<Vec<_>>>::default();
    m.set_render_sink(RenderMode::External, Capture(Rc::clone(&draws)));
    fifo_setup(&mut m);
    let original: Vec<u8> = [0x11; 64]
        .into_iter()
        .chain([0x22; 32])
        .chain([0x33; 32])
        .collect();
    m.write_physical(IMAGE, &original).unwrap();
    m.write_physical(RELOCATED, &original).unwrap();
    let mut palette = [0; 32];
    palette[2..4].copy_from_slice(&[255, 40]);
    m.write_physical(TLUT, &palette).unwrap();
    let mut setup = projection(16, 4);
    texture_coordinates(&mut setup);
    bp_commands(
        &mut setup,
        &[
            (0x88, 8 << 20 | (4 << 10) | 8), // C4, 9 × 5.
            (0x94, IMAGE >> 5),
            (0x80, 1 << 5),  // Mip-nearest samples no higher than 1.
            (0x84, 18 << 8), // Key includes level 2 at ceil(18/16).
            (0x64, TLUT >> 5),
            (0x65, 1 << 10),
        ],
    );
    stream(&mut m, &setup);
    let mut draw = Vec::new();
    draw_command(
        &mut draw,
        0x80,
        &rectangle(16., 4., -0.5),
        Some(&[[0.; 2]; 4]),
    );
    stream(&mut m, &draw);
    let snapshot = || {
        draws.borrow().last().unwrap().images[0]
            .as_ref()
            .unwrap()
            .clone()
    };
    let first = snapshot();
    assert_eq!(first.levels[..], [vec![0x11; 64], vec![0x22; 32]]);
    assert_eq!(first.key_mip.as_deref(), Some(&original[96..]));
    assert!(!first.key_unavailable);

    put(&mut m, IMAGE + 127, 1, 0x99);
    stream(&mut m, &draw);
    let modified_mip = snapshot();
    assert_ne!(modified_mip.id, first.id);
    assert_eq!(modified_mip.levels, first.levels);
    assert_eq!(modified_mip.key_mip.as_ref().unwrap()[31], 0x99);

    // Only level 1 changes: level 0 is kept from the cached capture, level 1 is new.
    put(&mut m, IMAGE + 64, 1, 0x77);
    stream(&mut m, &draw);
    let modified_level = snapshot();
    assert_eq!(modified_level.levels[0], first.levels[0]);
    assert_eq!(modified_level.levels[1][..2], [0x77, 0x22]);
    put(&mut m, IMAGE + 64, 1, 0x22);
    stream(&mut m, &draw);
    assert_eq!(snapshot().levels, first.levels);

    registers(&mut m, &[(0x94, RELOCATED >> 5)]);
    stream(&mut m, &draw);
    let moved = snapshot();
    assert_eq!(moved.source.unwrap().address, RELOCATED);
    assert_eq!(moved.levels, first.levels);
    assert_eq!(moved.key_mip, first.key_mip);

    put(&mut m, TLUT + 3, 1, 75);
    registers(&mut m, &[(0x65, 1 << 10)]);
    stream(&mut m, &draw);
    let modified_tlut = snapshot();
    assert_ne!(modified_tlut.id, moved.id);
    assert_eq!(modified_tlut.palette.as_ref().unwrap().bytes[3], 75);
    assert_eq!(moved.palette.as_ref().unwrap().bytes[3], 40);

    put(&mut m, TLUT + 3, 1, 40);
    registers(
        &mut m,
        &[
            (0x65, 1 << 10),
            (0x60, RELOCATED >> 5),
            (0x61, 8), // Load four consecutive TMEM lines from the relocated image.
            (0x63, 4),
            (0x8c, (1 << 21) | 8),
        ],
    );
    stream(&mut m, &draw);
    let preloaded = snapshot();
    assert!(preloaded.source.is_none());
    assert_eq!(preloaded.levels, first.levels);
    assert_eq!(preloaded.key_mip, first.key_mip);
    assert_eq!(
        preloaded.palette.as_ref().unwrap().bytes,
        first.palette.as_ref().unwrap().bytes
    );
}

fn issue_copy(m: &mut Machine, address: u32) {
    registers(
        m,
        &[
            (0x4a, 7 | (3 << 10)),
            (0x4b, address >> 5),
            (0x4d, 1),
            (0x52, copy_format(1)),
        ],
    );
}

#[test]
fn save_state_contains_unobserved_copy_bytes() {
    let (mut m, _) = gx_copy_machine([[71; 32]], false);
    m.write_physical(COPY_OUT, &[42; 32]).unwrap();
    issue_copy(&mut m, COPY_OUT);
    let saved = m.save_state().unwrap();
    m.restore_state(&saved).unwrap();
    assert_eq!(get(&mut m, COPY_OUT, 1), 71);
}

#[test]
fn direct_store_and_physical_write_preserve_other_copy_bytes() {
    let (mut m, _) = gx_copy_machine([[71; 32], [72; 32]], false);
    issue_copy(&mut m, COPY_OUT);
    m.cpu.msr |= alchemii_runtime::ppc::MSR_DR;
    m.map_boot_memory();
    put(&mut m, COPY_OUT | 0x8000_0000, 1, 91);
    assert_eq!(get(&mut m, (COPY_OUT + 1) | 0x8000_0000, 1), 71);
    m.cpu.msr = 0;
    m.map_boot_memory();
    issue_copy(&mut m, COPY_OUT);
    m.write_physical(COPY_OUT + 1, &[92]).unwrap();
    assert_eq!(m.ram(COPY_OUT, 4).unwrap(), [72, 92, 72, 72]);
}

#[test]
fn cold_instruction_fetch_sees_completed_copy() {
    let mut code = [0; 32];
    code[..4].copy_from_slice(&0x3860_0002_u32.to_be_bytes());
    let (mut m, _) = gx_copy_machine([code], false);
    m.force_fallback(true);
    m.write_physical(COPY_OUT, &0x3860_0001_u32.to_be_bytes())
        .unwrap();
    issue_copy(&mut m, COPY_OUT);
    m.cpu.pc = COPY_OUT;
    at(&mut m, 1);
    assert_eq!(m.cpu.gpr[3], 2);
}

#[test]
fn auxiliary_dma_reads_pending_copy_and_lands_after_pending_copy() {
    use alchemii_runtime::hw::DSP;

    let (mut m, _) = gx_copy_machine([[71; 32], [72; 32]], false);
    let dest = COPY_OUT + 32;
    m.write_physical(COPY_OUT, &[42; 96]).unwrap();
    issue_copy(&mut m, COPY_OUT);
    // The destination copy spans two tile rows. The DMA overwrites only the first.
    registers(
        &mut m,
        &[
            (0x4a, 7 | (7 << 10)),
            (0x4b, dest >> 5),
            (0x52, copy_format(1)),
        ],
    );
    for (address, count) in [(COPY_OUT, 32), (dest, 0x8000_0020)] {
        put(&mut m, DSP + 0x20, 4, address.into());
        put(&mut m, DSP + 0x24, 4, 0);
        put(&mut m, DSP + 0x28, 4, count);
        let due = m.time + 1_000;
        at(&mut m, due);
    }
    assert_eq!(get(&mut m, dest, 4), 0x4747_4747);
    assert_eq!(get(&mut m, dest + 32, 4), 0x4848_4848);
}

#[derive(Clone, Default)]
struct CopyDmaHost {
    audio: std::rc::Rc<std::cell::RefCell<Vec<alchemii_runtime::AudioBlock>>>,
    lines: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
}

impl Host for CopyDmaHost {
    fn audio(&mut self, block: alchemii_runtime::AudioBlock) {
        self.audio.borrow_mut().push(block);
    }

    fn log(&mut self, line: &str) {
        self.lines.borrow_mut().push(line.to_owned());
    }
}

#[test]
fn audio_dma_fetch_reads_pending_copy() {
    use alchemii_runtime::hw::DSP;

    let (mut m, _) = gx_copy_machine([[71; 32]], false);
    let host = CopyDmaHost::default();
    m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, host.clone());
    fifo_setup(&mut m);
    m.write_physical(COPY_OUT, &[42; 32]).unwrap();
    issue_copy(&mut m, COPY_OUT);
    put(&mut m, DSP + 0x30, 4, COPY_OUT.into());
    put(&mut m, DSP + 0x36, 2, 0x8001);
    assert_eq!(host.audio.borrow()[0].samples, [[0x4747; 2]; 8]);
}

#[test]
fn exi_dma_reads_pending_copy() {
    use alchemii_runtime::hw::EXI;

    let mut copied = [b'.'; 32];
    copied[..3].copy_from_slice(b"OK\r");
    let (mut m, _) = gx_copy_machine([copied], false);
    let host = CopyDmaHost::default();
    m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, host.clone());
    fifo_setup(&mut m);
    issue_copy(&mut m, COPY_OUT);
    put(&mut m, EXI, 4, 0x104);
    put(&mut m, EXI + 0x10, 4, 0xa001_0000);
    put(&mut m, EXI + 0x0c, 4, 0x35);
    put(&mut m, EXI + 4, 4, COPY_OUT.into());
    put(&mut m, EXI + 8, 4, 32);
    put(&mut m, EXI + 0x0c, 4, 7);
    assert!(host.lines.borrow().iter().any(|line| line == "OK"));
}

#[test]
fn queue_capacity_preserves_oldest_copy() {
    let (mut m, _) = gx_copy_machine([[71; 32]; 65], false);
    m.write_physical(COPY_OUT, &[42; 32]).unwrap();
    for i in 0..65 {
        issue_copy(&mut m, COPY_OUT + 32 * i);
    }
    assert_eq!(get(&mut m, COPY_OUT, 1), 71);
}

#[test]
fn a_single_load_resolves_both_adjacent_copies() {
    let (mut m, _) = gx_copy_machine([[71; 32], [72; 32]], false);
    m.write_physical(COPY_OUT, &[42; 64]).unwrap();
    issue_copy(&mut m, COPY_OUT);
    issue_copy(&mut m, COPY_OUT + 32);
    assert_eq!(get(&mut m, COPY_OUT + 31, 2), 0x4748);
}

#[test]
fn stores_and_cache_zero_replace_pending_prefixes_without_a_readback() {
    use alchemii_runtime::{
        RenderMode,
        rendering::{Command, CopyPixels, Range, Sink},
    };
    use std::{cell::Cell, rc::Rc};
    struct Reads(Rc<Cell<usize>>);
    impl Sink for Reads {
        fn submit(&mut self, _: Command) {}
        fn retains_overlapping_copies(&self, _: [u32; 2]) -> bool {
            true
        }
        fn read_copy(&mut self, _: Range) -> Option<CopyPixels> {
            self.0.set(self.0.get() + 1);
            Some(CopyPixels {
                size: [8, 4],
                rgba: vec![71; 128],
            })
        }
    }
    let mut m = machine(Profile::GameCube);
    let reads = Rc::new(Cell::new(0));
    m.set_render_sink(RenderMode::External, Reads(reads.clone()));
    fifo_setup(&mut m);
    issue_copy(&mut m, COPY_OUT);
    m.cpu.gpr[4] = COPY_OUT;
    evaluate(&mut m, &lower(0x7c00_07ec | (4 << 11))).unwrap();
    assert_eq!(m.ram(COPY_OUT, 32).unwrap(), &[0; 32]);
    assert_eq!(reads.get(), 0);

    issue_copy(&mut m, COPY_OUT);
    put(&mut m, COPY_OUT, 4, 0x1122_3344);
    put(&mut m, COPY_OUT + 4, 2, 0x5566);
    assert_eq!(get(&mut m, COPY_OUT + 4, 2), 0x5566);
    assert_eq!(reads.get(), 0);
    // A read crossing the boundary must merge the CPU and copy bytes.
    assert_eq!(get(&mut m, COPY_OUT + 4, 4), 0x5566_4747);
    assert_eq!(get(&mut m, COPY_OUT, 4), 0x1122_3344);
    assert_eq!(reads.get(), 1);
}

#[test]
fn cache_zero_preserves_a_pending_copy_in_the_other_tile_row() {
    let (mut m, _) = gx_copy_machine([[71; 32]], false);
    registers(
        &mut m,
        &[
            (0x4a, 7 | (7 << 10)),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 2),
            (0x52, copy_format(1)),
        ],
    );
    m.cpu.gpr[4] = COPY_OUT;
    evaluate(&mut m, &lower(0x7c00_07ec | (4 << 11))).unwrap();
    assert_eq!(get(&mut m, COPY_OUT, 4), 0);
    assert_eq!(get(&mut m, COPY_OUT + 64, 4), 0x4747_4747);
}

#[test]
fn a_write_in_a_stride_gap_does_not_hide_pending_rows() {
    let (mut m, _) = gx_copy_machine([[71; 32], [72; 32]], false);
    registers(
        &mut m,
        &[
            (0x4a, 7 | (7 << 10)),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 2),
            (0x52, copy_format(1)),
        ],
    );
    issue_copy(&mut m, COPY_OUT + 32);
    assert_eq!(
        m.ram(COPY_OUT, 96).unwrap(),
        [[71; 32], [72; 32], [71; 32]].concat()
    );
}

#[test]
fn locked_cache_dma_reads_pending_copy() {
    let (mut m, _) = gx_copy_machine([[71; 32]], false);
    m.write_spr(920, HID2_LCE).unwrap();
    issue_copy(&mut m, COPY_OUT);
    let cache = 0xe000_0040;
    m.write_spr(922, COPY_OUT).unwrap();
    m.write_spr(923, cache | 16 | 4 | 2).unwrap();
    assert_eq!(get(&mut m, cache, 4), 0x4747_4747);
}

#[test]
fn quantized_pair_and_reservation_loads_see_copy_bytes() {
    use alchemii_runtime::ppc::{HID2_PSE, MSR_FP};

    let (mut m, _) = gx_copy_machine([[71; 32], [72; 32]], false);
    m.cpu.msr = MSR_FP;
    m.cpu.spr[920] = HID2_PSE;
    m.cpu.spr[912] = 4 << 16; // Unsigned bytes, no scaling.
    issue_copy(&mut m, COPY_OUT);
    issue_copy(&mut m, COPY_OUT + 32);
    m.cpu.gpr[4] = COPY_OUT + 31;
    evaluate(&mut m, &lower(56 << 26 | 3 << 21 | 4 << 16)).unwrap();
    assert_eq!(m.cpu.fpr[3], [71f64.to_bits(), 72f64.to_bits()]);

    let (mut m, _) = gx_copy_machine([[71; 32]], false);
    issue_copy(&mut m, COPY_OUT);
    m.cpu.gpr[4] = COPY_OUT;
    evaluate(
        &mut m,
        &lower(31 << 26 | 3 << 21 | 4 << 16 | 5 << 11 | 20 << 1),
    )
    .unwrap();
    assert_eq!(m.cpu.gpr[3], 0x4747_4747);
    m.cpu.gpr[3] = 0x1234_5678;
    evaluate(
        &mut m,
        &lower(31 << 26 | 3 << 21 | 4 << 16 | 5 << 11 | 150 << 1 | 1),
    )
    .unwrap();
    assert_eq!(m.cpu.cr >> 28, 2);
    assert_eq!(get(&mut m, COPY_OUT, 4), 0x1234_5678);
}

#[test]
fn vi_scanout_reads_pending_texture_copy_from_ram() {
    use alchemii_runtime::{
        RenderMode,
        hw::VI,
        rendering::{Command, CopyPixels, Range, Sink},
    };

    #[derive(Clone, Default)]
    struct Scanout(std::rc::Rc<std::cell::RefCell<Option<Vec<u8>>>>);

    impl Sink for Scanout {
        fn submit(&mut self, command: Command) {
            if let Command::Present(present) = command {
                *self.0.borrow_mut() = present.yuyv;
            }
        }

        fn read_copy(&mut self, _: Range) -> Option<CopyPixels> {
            Some(CopyPixels {
                size: [8, 4],
                rgba: vec![71; 8 * 4 * 4],
            })
        }
    }

    let mut m = machine(Profile::GameCube);
    let sink = Scanout::default();
    m.set_render_sink(RenderMode::External, sink.clone());
    fifo_setup(&mut m);
    m.write_physical(COPY_OUT, &[42; 32]).unwrap();
    issue_copy(&mut m, COPY_OUT);
    put(&mut m, VI + 4, 4, 10);
    put(&mut m, VI + 0x1c, 4, COPY_OUT.into());
    put(&mut m, VI + 0x48, 4, 0x0102_0000);
    put(&mut m, VI, 4, 0x0011_0005);
    assert_eq!(m.run(2_000), Stop::Budget);
    assert_eq!(sink.0.borrow().as_deref(), Some(&[71; 32][..]));
}

#[test]
fn memory_card_dma_programs_pending_copy_bytes() {
    use alchemii_card::{Slot, flash_identifier, format};
    use alchemii_runtime::hw::EXI;

    let (mut m, _) = gx_copy_machine([[71; 32]], false);
    m.insert_memory_card(Slot::A, format(&flash_identifier(Slot::A, 4), 4).unwrap())
        .unwrap();
    m.write_physical(COPY_OUT, &[42; 32]).unwrap();
    issue_copy(&mut m, COPY_OUT);

    let command = |m: &mut Machine, bytes: &[u8]| {
        put(m, EXI, 4, 1);
        put(m, EXI, 4, 0x81);
        for &byte in bytes {
            put(m, EXI + 0x10, 4, u64::from(byte) << 24);
            put(m, EXI + 0xc, 4, 5);
        }
    };
    command(&mut m, &[0xf2, 0, 0, 3, 0x7e]);
    put(&mut m, EXI + 4, 4, COPY_OUT.into());
    put(&mut m, EXI + 8, 4, 32);
    put(&mut m, EXI + 0xc, 4, 7);
    put(&mut m, EXI, 4, 1);
    at(&mut m, 600_000);
    command(&mut m, &[0x52, 0, 0, 3, 0x7e, 0, 0, 0, 0]);
    put(&mut m, EXI + 4, 4, u64::from(COPY_OUT + 32));
    put(&mut m, EXI + 8, 4, 32);
    put(&mut m, EXI + 0xc, 4, 3);
    assert_eq!(m.ram(COPY_OUT + 32, 2).unwrap(), [71; 2]);
}

#[test]
fn disc_dma_overwrites_only_the_destination_half_of_a_copy() {
    use alchemii_runtime::hw::DI;

    let (mut m, _) = gx_copy_machine([[71; 32]], false);
    registers(
        &mut m,
        &[
            (0x4a, 7 | (7 << 10)),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 1),
            (0x52, copy_format(1)),
        ],
    );
    for (reg, value) in [(8, 0x1200_0000), (20, COPY_OUT), (24, 32), (28, 3)] {
        put(&mut m, DI + reg, 4, value.into());
    }
    at(&mut m, 600_000);
    assert_eq!(get(&mut m, COPY_OUT + 4, 4), 0x2002_0402);
    assert_eq!(get(&mut m, COPY_OUT + 32, 4), 0x4747_4747);
}

#[test]
fn a_covering_strided_copy_supersedes_an_older_copy_at_a_different_base() {
    use alchemii_runtime::{
        RenderMode,
        rendering::{Command, CopyPixels, Range, Sink},
    };

    struct ReadNewest;
    impl Sink for ReadNewest {
        fn submit(&mut self, _: Command) {}

        fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
            assert_eq!(range.address, COPY_OUT);
            Some(CopyPixels {
                size: [8, 12],
                rgba: vec![71; 8 * 12 * 4],
            })
        }
    }

    let mut m = machine(Profile::GameCube);
    m.set_render_sink(RenderMode::External, ReadNewest);
    fifo_setup(&mut m);
    registers(
        &mut m,
        &[
            (0x4a, 7 | (7 << 10)),
            (0x4b, (COPY_OUT + 64) >> 5),
            (0x4d, 2),
            (0x52, copy_format(1)),
        ],
    );
    registers(
        &mut m,
        &[
            (0x4a, 7 | (11 << 10)),
            (0x4b, COPY_OUT >> 5),
            (0x52, copy_format(1)),
        ],
    );

    assert_eq!(get(&mut m, COPY_OUT + 128, 1), 71);
}

#[test]
fn partial_overlap_reads_only_the_generations_that_own_the_requested_bytes() {
    use alchemii_runtime::{
        RenderMode,
        rendering::{Command, CopyPixels, Range, Sink},
    };
    use std::{cell::RefCell, rc::Rc};

    struct Readbacks(Rc<RefCell<Vec<u32>>>);

    impl Sink for Readbacks {
        fn submit(&mut self, _: Command) {}

        fn reads_frame_copies(&self) -> bool {
            true
        }

        fn retains_overlapping_copies(&self, _: [u32; 2]) -> bool {
            true
        }

        fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
            self.0.borrow_mut().push(range.address);
            let (size, value) = match (range.address - COPY_OUT, range.bytes) {
                (0, 160) => ([8, 12], 71),
                (64, 64) => ([8, 8], 93),
                (64, 32) => ([16, 1], 255),
                _ => panic!("unexpected copy range {range:?}"),
            };
            Some(CopyPixels {
                size,
                rgba: vec![value; size[0] * size[1] * 4],
            })
        }
    }

    for frame in [false, true] {
        let mut m = machine(Profile::GameCube);
        let reads = Rc::new(RefCell::new(Vec::new()));
        m.set_render_sink(RenderMode::External, Readbacks(Rc::clone(&reads)));
        m.write_physical(COPY_OUT, &[42; 160]).unwrap();
        fifo_setup(&mut m);
        registers(
            &mut m,
            &[
                (0x4a, 7 | (11 << 10)),
                (0x4b, COPY_OUT >> 5),
                (0x4d, 2),
                (0x52, copy_format(1)),
            ],
        );
        let (size, control, newest, gap) = if frame {
            (15, 1 << 14, 235, 42)
        } else {
            (7 | (7 << 10), copy_format(1), 93, 93)
        };
        registers(
            &mut m,
            &[
                (0x4a, size),
                (0x4b, (COPY_OUT + 64) >> 5),
                (0x4d, 1),
                (0x52, control),
            ],
        );

        assert!(reads.borrow().is_empty());
        assert_eq!(get(&mut m, COPY_OUT + 64, 1), newest);
        assert_eq!(*reads.borrow(), [COPY_OUT + 64]);
        assert_eq!(get(&mut m, COPY_OUT, 1), 71);
        assert_eq!(*reads.borrow(), [COPY_OUT + 64, COPY_OUT]);
        assert_eq!(get(&mut m, COPY_OUT + 64, 1), newest);
        assert_eq!(get(&mut m, COPY_OUT + 96, 1), gap);
        assert_eq!(get(&mut m, COPY_OUT + 128, 1), 71);
    }
}

#[test]
fn a_pixel_budget_keeps_small_pending_copies_resident_until_full() {
    use alchemii_runtime::{
        RenderMode,
        rendering::{Command, CopyPixels, Range, Sink},
    };
    use std::{cell::Cell, rc::Rc};

    struct Readbacks(Rc<Cell<usize>>);

    impl Sink for Readbacks {
        fn submit(&mut self, _: Command) {}

        fn pending_copy_pixel_budget(&self) -> Option<usize> {
            Some(65 * 32)
        }

        fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
            assert_eq!(range.address, COPY_OUT);
            self.0.set(self.0.get() + 1);
            Some(CopyPixels {
                size: [8, 4],
                rgba: vec![71; 8 * 4 * 4],
            })
        }
    }

    let mut m = machine(Profile::GameCube);
    let reads = Rc::new(Cell::new(0));
    m.set_render_sink(RenderMode::External, Readbacks(Rc::clone(&reads)));
    fifo_setup(&mut m);
    for index in 0..65 {
        issue_copy(&mut m, COPY_OUT + index * 32);
    }
    assert_eq!(reads.get(), 0);
    issue_copy(&mut m, COPY_OUT + 65 * 32);
    assert_eq!(reads.get(), 1);
    assert_eq!(get(&mut m, COPY_OUT, 1), 71);
    assert_eq!(reads.get(), 1);
}
