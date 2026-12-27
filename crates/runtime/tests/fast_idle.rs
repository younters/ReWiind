#![allow(clippy::unwrap_used)]

#[rustfmt::skip]
#[allow(clippy::all, unused)]
#[path = "fast_idle/polls.rs"]
mod polls;

use alchemii_runtime::{
    Config, Event, FastIdleStats, HardwareConfig, Host, Machine, NullBus, Profile, Stop,
    hw::{CP, DSP, FIFO, PE, PI, VI},
    ppc::{Access, MSR_DR, State, Store},
};

struct Silent;
impl Host for Silent {}

const LOOP: u32 = 0x4000;

fn machine(fast: bool) -> Machine {
    let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
    machine.attach_gamecube(HardwareConfig::default(), vec![], None, Silent);
    machine.cpu.pc = LOOP;
    machine
        .write_physical(LOOP, &0x4800_0000u32.to_be_bytes())
        .unwrap();
    machine.set_fast_idle(fast);
    assert_eq!(machine.run(1), Stop::Budget);
    machine
}

fn read(machine: &mut Machine, address: u32, width: u8) -> u64 {
    machine.load(Access { address, width }).unwrap()
}

fn write(machine: &mut Machine, address: u32, width: u8, value: u64) {
    machine
        .store(Store {
            access: Access { address, width },
            value,
        })
        .unwrap();
}

#[test]
fn vi_bounds_horizontal_and_vertical_polls() {
    for (address, width, transition) in
        [(VI + 0x2e, 2, 37), (VI + 0x2c, 2, 721), (VI + 0x2c, 4, 37)]
    {
        let mut m = machine(true);
        write(&mut m, VI, 4, 0x0022_0001);
        write(&mut m, VI + 4, 4, 10);
        write(&mut m, VI + 12, 4, 0x0003_0006);
        write(&mut m, VI + 16, 4, 0x0004_0005);
        assert_eq!(m.run(1), Stop::Budget); // Service the field start.
        let before = m.time;
        let value = read(&mut m, address, width);
        m.skip_fast_idle(2_000, 4, &[(address, width)]);
        assert_eq!(m.time, before + (transition - 1 - before) / 4 * 4);
        assert_eq!(read(&mut m, address, width), value);
        let stats = m.fast_idle_stats();
        m.skip_fast_idle(2_000, 4, &[(address, width)]);
        assert_eq!(m.fast_idle_stats(), stats);
        assert_eq!(m.run(transition - m.time), Stop::Budget);
        assert_ne!(read(&mut m, address, width), value);
    }
}

#[test]
fn non_destructive_polls_count_separately_from_exact_skips() {
    let mut m = machine(true);
    let polls = [
        (DSP, 2),
        (DSP + 4, 2),
        (DSP + 10, 2),
        (DSP + 0x36, 2),
        (DSP + 0x3a, 2),
        (PI, 4),
        (PI + 4, 4),
        (CP, 2),
        (PE + 0xa, 2),
        (PE + 0xe, 2),
        (0x2000, 4),
    ];
    m.skip_idle(5, 1);
    m.skip_fast_idle(21, 4, &polls);
    assert_eq!(m.time, 21);
    assert_eq!(m.idle_skipped(), 4);
    assert_eq!(
        m.fast_idle_stats(),
        FastIdleStats {
            fast_idle_loops_skipped: 1,
            fast_idle_instructions_skipped: 16,
        }
    );
}

#[test]
fn destructive_or_unrecognized_reads_and_disabled_mode_cannot_skip() {
    let mut m = machine(true);
    for poll in [
        (DSP + 6, 2),
        (DSP + 6, 1),
        (DSP + 7, 1),
        (DSP + 4, 4),
        (DSP + 5, 2),
        (DSP + 8, 2),
        (VI + 0x80, 4),
        (0x0c00_6800, 4),
        (0x0100_0000, 3),
        (0x0400_0000, 4),
    ] {
        m.skip_fast_idle(61, 4, &[(PI, 4), poll]);
        assert_eq!(m.time, 1, "unexpected skip for {poll:?}");
    }
    m.set_fast_idle(false);
    m.skip_fast_idle(61, 4, &[(PI, 4)]);
    assert_eq!(m.time, 1);
    assert_eq!(m.fast_idle_stats(), FastIdleStats::default());
    m.skip_idle(61, 1);
    assert_eq!(m.time, 61);
    assert_eq!(m.idle_skipped(), 60);
}

#[test]
fn data_translation_and_event_bounds_apply_to_every_load() {
    let mut m = machine(true);
    m.cpu.msr |= MSR_DR;
    m.skip_fast_idle(100, 4, &[(0xcc00_3000, 4)]);
    assert_eq!(m.time, 1);
    m.write_spr(536, 0xcc00_0002).unwrap();
    m.write_spr(537, 0x0c00_0002).unwrap();
    m.schedule(20, Event::External(true));
    m.skip_fast_idle(100, 4, &[(0xcc00_3000, 4)]);
    assert_eq!(m.time, 17);
    assert_eq!(m.fast_idle_stats().fast_idle_instructions_skipped, 16);
}

#[test]
fn skips_only_whole_periods_before_decrementer_underflow() {
    let mut m = machine(true);
    m.write_spr(22, 1).unwrap();
    m.skip_fast_idle(100, 4, &[(0x2000, 4)]);
    assert_eq!(m.time, 21);
    assert_eq!(m.read_spr(22).unwrap(), 0);
    assert_eq!(m.fast_idle_stats().fast_idle_instructions_skipped, 20);
}

#[test]
fn cp_busy_transition_bounds_poll_without_a_scheduled_signal() {
    let mut m = machine(true);
    for (offset, value) in [(12, 0x8000), (16, 0x8020), (20, 0x8000)] {
        write(&mut m, PI + offset, 4, value);
    }
    for (offset, value) in [
        (0x20, 0x8000u32),
        (0x24, 0x8020),
        (0x34, 0x8000),
        (0x38, 0x8000),
    ] {
        write(&mut m, CP + offset, 4, value.rotate_left(16).into());
    }
    write(&mut m, CP + 2, 2, 0x11);
    for _ in 0..8 {
        write(&mut m, FIFO, 4, 0);
    }
    assert_eq!(read(&mut m, CP, 2) & 12, 0);
    m.skip_fast_idle(200, 4, &[(CP, 2)]);
    assert_eq!(m.time, 13);
    assert_eq!(read(&mut m, CP, 2) & 12, 0);
    assert_eq!(m.run(4), Stop::Budget);
    assert_eq!(read(&mut m, CP, 2) & 12, 12);
}

#[test]
fn boundary_path_skips_only_after_a_complete_taken_iteration() {
    let mut m = machine(true);
    // lhz r3,0(r4); andi. r3,r3,1; beq LOOP
    let words = [0xa064_0000u32, 0x7063_0001, 0x4182_fff8];
    m.cpu.gpr[4] = DSP + 4;
    // Use a fresh I-cache line, since machine() fetched the original self-branch.
    m.write_physical(LOOP + 32, &words.map(u32::to_be_bytes).concat())
        .unwrap();
    m.cpu.pc = LOOP + 32;
    m.region_abort_idle(40, 0, 0, LOOP + 32, 3 << 16, 0, &mut [(0, 2)], &[0]);
    assert_eq!(m.time, 40);
    assert_eq!(m.cpu.pc, LOOP + 32);
    assert_eq!(m.fast_idle_stats().fast_idle_instructions_skipped, 36);

    m.cpu.gpr[4] = 0x2000;
    m.write_physical(0x2000, &[0, 1]).unwrap();
    m.region_abort_idle(100, 0, 0, LOOP + 32, 3 << 16, 0, &mut [(0, 2)], &[0]);
    assert_eq!(m.time, 43);
    assert_eq!(m.cpu.pc, LOOP + 44);
    assert_eq!(m.fast_idle_stats().fast_idle_loops_skipped, 1);
}

#[test]
fn boundary_path_keeps_completed_inline_loads() {
    let mut m = machine(true);
    let pc = LOOP + 32;
    // lwz r3,0(r4); lhz r3,0(r3); andi. r0,r3,1; beq pc
    let words = [0x8064_0000u32, 0xa063_0000, 0x7060_0001, 0x4182_fff4];
    m.write_physical(pc, &words.map(u32::to_be_bytes).concat())
        .unwrap();
    m.write_physical(0x2000, &(DSP + 4).to_be_bytes()).unwrap();
    m.cpu.pc = pc;
    m.cpu.gpr[4] = 0x2000;
    m.cpu.gpr[3] = m.fast_load::<4>(0, m.cpu.gpr[4]).unwrap() as u32;
    let mut captured_polls = [(0x2000, 4), (0, 2)];
    m.region_abort_idle(41, 0, 0, pc, (4 << 16) | 1, 0, &mut captured_polls, &[0, 1]);
    assert_eq!(captured_polls, [(0x2000, 4), (DSP + 4, 2)]);
    assert_eq!(m.cpu.gpr[3], 0);
    assert_eq!(m.cpu.pc, pc);
    assert_eq!(m.time, 41);
    assert_eq!(m.fast_idle_stats().fast_idle_instructions_skipped, 36);
}

const POLL_PC: u32 = LOOP + 32;
const MAIL_HIGH: u32 = 0xcc00_5000;
const MAIL_LOW: u32 = 0xcc00_5006;

fn prepare_poll(m: &mut Machine, address: u32, deadline: u64) {
    let words = [
        0x3c60_cc00,                      // lis r3,0xcc00
        0xa063_0000 | (address & 0xffff), // lhz r3,offset(r3)
        0x7060_8000,                      // andi. r0,r3,0x8000
        0x4082_fff4,                      // bne -12
    ];
    m.write_physical(POLL_PC, &words.map(u32::to_be_bytes).concat())
        .unwrap();
    m.write_spr(536, 0xcc00_0002).unwrap();
    m.write_spr(537, 0x0c00_0002).unwrap();
    m.cpu.msr |= MSR_DR;
    m.cpu.pc = POLL_PC;
    m.refresh_limits(deadline);
}

#[test]
fn generated_overwriting_poll_skips_before_event_on_boundary_path() {
    let mut m = machine(true);
    write(&mut m, DSP, 4, 0x1234_5678);
    let start = m.time;
    m.schedule(start + 36, Event::External(true));
    let deadline = start + 40;
    prepare_poll(&mut m, MAIL_HIGH, deadline);
    // A pending hardware refresh makes the inline read abort after the lis.
    m.configure_dsp(false, None, None).unwrap();
    assert_eq!(m.fast_load::<2>(0, MAIL_HIGH), None);
    assert_eq!(polls::f1(&mut m, 0, deadline, 1), 0);
    assert_eq!(m.cpu.gpr[3], 0x9234);
    assert_eq!(m.cpu.pc, POLL_PC);
    assert_eq!(m.time, start + 32);
    assert_eq!(m.fast_idle_stats().fast_idle_instructions_skipped, 28);
}

#[cfg(all(feature = "desktop", not(target_arch = "wasm32")))]
#[test]
fn generated_overwriting_poll_skips_before_quantum_on_inline_path() {
    use alchemii_runtime::desktop::attach_fast_dsp;

    let mut m = Machine::new(
        Config {
            core_hz: 1_000_000,
            ..Config::new(Profile::GameCube)
        },
        NullBus,
    );
    m.attach_gamecube(HardwareConfig::default(), vec![], None, Silent);
    m.write_physical(LOOP, &0x4800_0000u32.to_be_bytes())
        .unwrap();
    m.cpu.pc = LOOP;
    m.set_fast_idle(true);
    attach_fast_dsp(&mut m, 0.240).unwrap();

    write(&mut m, DSP + 0x0a, 2, 0x800);
    assert_eq!(m.run(20), Stop::Budget);
    assert_eq!(read(&mut m, DSP + 4, 4), 0x8071_feed);
    // Upload a DSP program that waits for and then consumes the CPU mail.
    let program = [
        0x00deu16, 0xfffe, 0x02c0, 0x8000, 0x029c, 0, 0x00d8, 0xffff, 0x0021,
    ];
    m.write_physical(0x8000, &program.map(u16::to_be_bytes).concat())
        .unwrap();
    for mail in [
        0x80f3_a001,
        0x8000,
        0x80f3_a002,
        18,
        0x80f3_c002,
        0,
        0x80f3_d001,
        0,
    ] {
        write(&mut m, DSP, 4, mail);
        assert_eq!(m.run(5), Stop::Budget);
    }
    let start = m.time;
    let quantum_end = 300;
    write(&mut m, DSP, 4, 0x1234_5678);
    prepare_poll(&mut m, MAIL_HIGH, quantum_end + 40);
    assert_eq!(m.fast_load::<2>(0, MAIL_HIGH), Some(0x8000));
    assert_eq!(m.fast_limit, quantum_end);
    assert_eq!(polls::f1(&mut m, 0, quantum_end + 40, 1), 0);
    assert_eq!(m.time, quantum_end);
    assert_eq!(
        m.fast_idle_stats().fast_idle_instructions_skipped,
        (quantum_end - 1 - start) / 4 * 4 - 4
    );
}

fn check_destructive_mailbox_read(mut m: Machine, fast_dsp: bool) {
    write(&mut m, DSP + 0x0a, 2, 0x800);
    assert_eq!(
        m.run(20 * u64::from(m.config().core_hz / 1_000_000)),
        Stop::Budget
    );
    assert_eq!(read(&mut m, DSP + 4, 2), 0x8071);
    let start = m.time;
    let deadline = start + 40;
    prepare_poll(&mut m, MAIL_LOW, deadline);
    assert_eq!(m.fast_load::<2>(0, MAIL_LOW), None);
    assert_eq!(polls::f2(&mut m, 0, deadline, 1), 0);
    assert_eq!(m.cpu.gpr[3], 0xfeed);
    assert_eq!(m.cpu.pc, POLL_PC);
    assert_eq!(m.time, start + 4);
    assert_eq!(read(&mut m, MAIL_LOW - 2, 2) & 0x8000, 0);
    assert_eq!(polls::f2(&mut m, 0, deadline, 1), 0);
    if fast_dsp {
        assert_eq!(m.cpu.gpr[3], 0);
        assert_eq!(m.cpu.pc, POLL_PC + 16);
    } else {
        assert_eq!(m.cpu.gpr[3], 0xfeed);
        assert_eq!(m.cpu.pc, POLL_PC);
    }
    assert_eq!(m.time, start + 8);
    assert_eq!(m.fast_idle_stats(), FastIdleStats::default());
}

#[test]
fn generated_overwriting_poll_never_skips_a_destructive_mailbox_read() {
    check_destructive_mailbox_read(machine(true), false);

    #[cfg(all(feature = "desktop", not(target_arch = "wasm32")))]
    {
        let mut m = machine(true);
        alchemii_runtime::desktop::attach_fast_dsp(&mut m, 0.001).unwrap();
        check_destructive_mailbox_read(m, true);
    }
}
