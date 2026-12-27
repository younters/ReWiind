#![cfg(all(feature = "desktop", not(target_arch = "wasm32")))]
#![allow(clippy::unwrap_used)]

use alchemii_runtime::{
    Config, HardwareConfig, Host, Machine, NullBus, Profile, Stop,
    desktop::{attach_fast_dsp, finish_fast_dsp},
    hw::{DSP, PI, dsp_dry_statistics},
    ppc::{Access, MSR_DR, State, Store},
};

const SELECT: u32 = 0x800;
const IRQ: u32 = 0x80;
const IRQ_MASK: u32 = 0x100;
const PENDING: u32 = 0x8000;
const HALT: u32 = 4;
const DSP_LINE: u32 = 0x40;

struct HostStub;
impl Host for HostStub {}

fn machine(profile: Profile, quantum_ms: f64) -> Machine {
    machine_with_config(
        Config {
            core_hz: 1_000_000,
            ..Config::new(profile)
        },
        quantum_ms,
    )
}

fn machine_with_config(config: Config, quantum_ms: f64) -> Machine {
    let mut machine = Machine::new(config, NullBus);
    machine.attach_gamecube(HardwareConfig::default(), vec![], None, HostStub);
    // The PowerPC runs a guest branch-to-self for the duration of the DSP test.
    machine
        .write_physical(0x4000, &0x4800_0000u32.to_be_bytes())
        .unwrap();
    machine.cpu.pc = 0x4000;
    attach_fast_dsp(&mut machine, quantum_ms).unwrap();
    machine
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

fn advance(m: &mut Machine, to: u64) {
    assert_eq!(m.run(to - m.time), Stop::Budget);
    assert_eq!(m.time, to);
}

fn put_words(m: &mut Machine, addr: u32, words: &[u16]) {
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_be_bytes()).collect();
    m.write_physical(addr, &bytes).unwrap();
}

fn upload(m: &mut Machine, program: &[u16]) {
    write(m, DSP + 0x0a, 2, SELECT | IRQ_MASK);
    write(m, PI + 4, 4, DSP_LINE);
    advance(m, 20 * u64::from(m.config().core_hz / 1_000_000));
    assert_eq!(read(m, DSP + 4, 4), 0x8071_feed);
    upload_from_loader(m, program);
}

fn upload_from_loader(m: &mut Machine, program: &[u16]) {
    put_words(m, 0x8000, program);
    for mail in [
        0x80f3_a001,
        0x8000,
        0x80f3_a002,
        program.len() as u32 * 2,
        0x80f3_c002,
        0,
        0x80f3_d001,
        0,
    ] {
        write(m, DSP, 4, mail);
        advance(m, m.time + 5 * u64::from(m.config().core_hz / 1_000_000));
        assert_eq!(read(m, DSP, 2) & PENDING, 0);
    }
}

fn dsp_state(m: &mut Machine) -> serde_json::Value {
    let bytes = m.save_state().unwrap();
    let len = u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let json: serde_json::Value = serde_json::from_slice(&bytes[12..12 + len]).unwrap();
    json["hardware"]["dsp_interface"].clone()
}

#[test]
fn worker_publishes_dma_mail_and_irq_at_boundaries_and_acks_immediately() {
    let dry = dsp_dry_statistics();
    for profile in [Profile::GameCube, Profile::Wii] {
        let mut m = machine(profile, 0.240);
        m.write_spr(536, 0xcc00_0002).unwrap();
        m.write_spr(537, 0x0c00_0002).unwrap();
        let main_high = if profile == Profile::Wii { 0x1000 } else { 0 };
        let sample_high = main_high / 2;
        let main = u32::from(main_high) << 16;
        let program = [
            0x00de,
            0xfffe,
            0x02c0,
            PENDING as u16,
            0x029c,
            0, // wait for CPU mail
            0x00d8,
            0xffff, // take CPU mail
            0x16ce,
            main_high,
            0x16cf,
            0x1ffc,
            0x16cd,
            0,
            0x16c9,
            0,
            0x16cb,
            8, // RAM -> DSP, across pages
            0x16cf,
            0x3000,
            0x16c9,
            1,
            0x16cb,
            8, // DSP -> RAM
            0x16d1,
            2, // accelerator raw 16-bit format
            0x16d8,
            sample_high,
            0x16d9,
            0x0800, // read sample at bank + 0x1000
            0x00d9,
            0xffd3,
            0x16d8,
            sample_high | 0x8000,
            0x16d9,
            0x0800,
            0x00f8,
            0xffd3, // write CPU mail to sample memory
            0x16d8,
            sample_high,
            0x16d9,
            0x0800,
            0x00d8,
            0xffd3, // read back worker's own sample write immediately
            0x00f9,
            0xfffd,
            0x16fb,
            1, // first reply and PI interrupt
            0x00de,
            0xfffc,
            0x02c0,
            PENDING as u16,
            0x029d,
            48, // wait for CPU to consume
            0x00f8,
            0xfffd,
            0x0021, // second reply and halt
        ];
        upload(&mut m, &program);
        // This AUX DMA starts at the boundary at t=300 and finishes before t=540.
        m.write_physical(0x5000, &[0x65; 32]).unwrap();
        if profile == Profile::GameCube {
            write(&mut m, DSP + 0x20, 4, 0x5000);
            write(&mut m, DSP + 0x24, 4, 0x1000);
            write(&mut m, DSP + 0x28, 4, 32);
        } else {
            m.write_physical(main + 0x1000, &[0x65; 32]).unwrap();
        }
        // Exercise both a physical store and a run-time scalar store on adjacent pages.
        m.write_physical(main + 0x1ffc, &[0xaa; 4]).unwrap();
        write(&mut m, main + 0x2000, 4, 0xbbbb_bbbb);
        advance(&mut m, 550);
        write(&mut m, DSP, 4, 0x1234_5678);
        assert_eq!(read(&mut m, DSP, 2) & PENDING, PENDING);
        advance(&mut m, 790);
        assert_eq!(read(&mut m, DSP, 2) & PENDING, PENDING);
        assert_eq!(read(&mut m, PI, 4) & DSP_LINE, 0);
        m.cpu.msr |= MSR_DR;
        assert_eq!(m.fast_load::<2>(0, 0xcc00_5000), Some(0x9234));
        m.cpu.msr &= !MSR_DR;
        m.write_physical(main + 0x3000, &[0xdd; 8]).unwrap();
        advance(&mut m, 1019);
        assert_eq!(m.ram(main + 0x3000, 8).unwrap(), [0xdd; 8]);
        assert_eq!(read(&mut m, DSP + 4, 2) & PENDING, 0);
        advance(&mut m, 1020);
        assert_eq!(
            m.ram(main + 0x3000, 8).unwrap(),
            [0xaa, 0xaa, 0xaa, 0xaa, 0xbb, 0xbb, 0xbb, 0xbb]
        );
        assert_eq!(read(&mut m, DSP, 2) & PENDING, 0);
        assert_eq!(read(&mut m, DSP + 4, 2) & PENDING, PENDING);
        assert_eq!(read(&mut m, PI, 4) & DSP_LINE, DSP_LINE);
        m.cpu.msr |= MSR_DR;
        assert_eq!(m.fast_load::<2>(0, 0xcc00_5000), Some(0x1234));
        assert_eq!(m.fast_load::<2>(0, 0xcc00_5006), None);
        m.cpu.msr &= !MSR_DR;
        assert_eq!(read(&mut m, DSP + 6, 2), 0x6565);
        assert_eq!(read(&mut m, DSP + 6, 2), 0);
        assert_eq!(read(&mut m, DSP + 4, 2) & PENDING, 0);

        write(&mut m, DSP + 0x0a, 2, SELECT); // mask the interrupt
        assert_eq!(read(&mut m, PI, 4) & DSP_LINE, 0);
        assert_eq!(read(&mut m, DSP + 0x0a, 2) & IRQ, IRQ);
        write(&mut m, DSP + 0x0a, 2, SELECT | IRQ_MASK); // unmask it
        assert_eq!(read(&mut m, PI, 4) & DSP_LINE, DSP_LINE);
        write(&mut m, DSP + 0x0a, 2, SELECT | IRQ | IRQ_MASK); // acknowledge it
        assert_eq!(read(&mut m, PI, 4) & DSP_LINE, 0);

        advance(&mut m, 1260);
        assert_eq!(read(&mut m, DSP + 4, 2) & PENDING, 0);
        advance(&mut m, 1500);
        assert_eq!(read(&mut m, DSP + 6, 2), 0x5678);
        assert_eq!(read(&mut m, DSP + 0x0a, 2) & HALT, HALT);
        if profile == Profile::GameCube {
            write(&mut m, DSP + 0x20, 4, 0x5100);
            write(&mut m, DSP + 0x24, 4, 0x1000);
            write(&mut m, DSP + 0x28, 4, 0x8000_0020);
            advance(&mut m, 1514);
            assert_eq!(m.ram(0x5100, 3).unwrap(), [0x56, 0x78, 0x65]);
        } else {
            assert_eq!(m.ram(main + 0x1000, 3).unwrap(), [0x56, 0x78, 0x65]);
        }
        let stats = dsp_state(&mut m)["execution"].clone();
        assert_eq!(stats["cpu_mail_taken"], 9);
        assert_eq!(stats["dsp_mail_taken"], 3);
        assert_eq!(stats["dsp_interrupts_sent"], 1);
        assert_eq!(stats["dsp_interrupts_cleared"], 1);
        finish_fast_dsp(&mut m).unwrap();
    }
    assert_eq!(dsp_dry_statistics(), dry);
}

#[test]
fn worker_skips_call_loops_and_wakes_on_mail_at_quantum_boundaries() {
    let mut m = machine_with_config(Config::new(Profile::GameCube), 10.0);
    upload(
        &mut m,
        &[
            0x0081,
            1, // LRI AR1, 1
            0x02bf,
            18, // CALL the CMBH poll
            0x029c,
            2, // repeat until CPU mail is pending
            0x00d8,
            0xffff, // take CPU mail in AX0L
            0x00f8,
            0xfffd, // echo it
            0x02bf,
            27, // CALL the DMBH poll
            0x029d,
            10, // repeat until the CPU takes the echo
            0x16fd,
            0xbabe, // send a second reply
            0x0021,
            0, // HALT, padding
            0x00de,
            0xfffe, // CMBH poll
            0x00e1,
            0x0080, // temporarily write DMEM
            0x00e0,
            0x0080, // restore it
            0x02c0,
            PENDING as u16,
            0x02df, // RET
            0x00de,
            0xfffc, // DMBH poll
            0x02c0,
            PENDING as u16,
            0x02df, // RET
        ],
    );

    let cycles = 4_860_000;
    let start = m.time;
    write(&mut m, DSP, 4, 0x1234_5678);
    advance(&mut m, start + cycles);
    assert_eq!(read(&mut m, DSP, 2) & PENDING, PENDING);
    assert_eq!(read(&mut m, DSP + 4, 2) & PENDING, 0);
    advance(&mut m, start + 2 * cycles - 1);
    assert_eq!(read(&mut m, DSP + 4, 2) & PENDING, 0);
    advance(&mut m, start + 2 * cycles);
    assert_eq!(read(&mut m, DSP, 2) & PENDING, 0);
    assert_eq!(read(&mut m, DSP + 4, 4), 0x8000_5678);
    assert_eq!(read(&mut m, DSP + 4, 2) & PENDING, 0);

    // The third quantum already started when the CPU consumed the echo.
    advance(&mut m, start + 3 * cycles);
    assert_eq!(read(&mut m, DSP + 4, 2) & PENDING, 0);
    advance(&mut m, start + 4 * cycles);
    assert_eq!(read(&mut m, DSP + 4, 4), 0x8000_babe);
    assert_eq!(read(&mut m, DSP + 0x0a, 2) & HALT, HALT);

    let dsp = dsp_state(&mut m);
    // At the fourth boundary's start the PC is at ANDCF in the DMBH poll.
    // Finish that stale poll (3 steps), poll again (5), then send and halt (2).
    assert_eq!(dsp["execution"]["instructions"], 3 * 810_000 + 10);
    assert_eq!(dsp["execution"]["skipped"], 0);
    assert_eq!(dsp["execution"]["cpu_mail_taken"], 9);
    assert_eq!(dsp["core"]["pc"], 17);
    assert_eq!(dsp["core"]["regs"]["ax_l"][0], 0x5678);
    assert_eq!(dsp["core"]["regs"]["ac"][0], 0);
    assert_eq!(dsp["core"]["dmem"][0x0080], 0);
    finish_fast_dsp(&mut m).unwrap();
}

#[test]
fn worker_hands_program_switch_back_to_machine_and_can_save_in_flight() {
    let mut m = machine(Profile::GameCube, 0.240);
    let replacement = [0x16fd, 0xabcd, 0x0021, 0];
    put_words(&mut m, 0x9000, &replacement);
    upload(
        &mut m,
        &[
            0x0080, 0x0020, 0x0084, 0, 0x0085, 0x9000, 0x0086, 0x0020, 0x0087, 8, 0x02bf, 0x80b5,
        ],
    );
    advance(&mut m, 299);
    assert_eq!(read(&mut m, DSP + 4, 2) & PENDING, 0);
    advance(&mut m, 300);
    assert_eq!(read(&mut m, DSP + 4, 2) & PENDING, 0);
    let snapshot = m.save_state().unwrap();
    assert_eq!(read(&mut m, DSP + 6, 2), 0xabcd);
    assert_eq!(read(&mut m, DSP + 0x0a, 2) & HALT, HALT);
    m.restore_state(&snapshot).unwrap();
    assert_eq!(read(&mut m, DSP + 6, 2), 0xabcd);
    let dsp = dsp_state(&mut m);
    assert_eq!(dsp["uploads"][1]["switch"]["instruction_bytes_copied"], 8);
    assert_eq!(dsp["execution"]["irom"]["32949"]["first_cycle"], 102);
    finish_fast_dsp(&mut m).unwrap();
}

#[test]
fn reset_and_mail_writes_are_replayed_in_order_and_drop_cancels_pending_work() {
    let mut m = machine(Profile::GameCube, 0.240);
    upload(&mut m, &[0x029f, 0]);
    write(&mut m, DSP, 4, 0x0000_1234);
    write(&mut m, DSP + 0x0a, 2, SELECT | HALT | 1);
    write(&mut m, DSP, 4, 0x0000_5678);
    assert_eq!(read(&mut m, DSP + 0x0a, 2) & HALT, 0);
    advance(&mut m, 300);
    assert_eq!(read(&mut m, DSP + 0x0a, 2) & 5, 5);
    assert_eq!(read(&mut m, DSP + 2, 2), 0x5678);
    assert_eq!(read(&mut m, DSP, 2) & PENDING, PENDING);
    finish_fast_dsp(&mut m).unwrap();

    // A very large quantum must not keep Drop waiting for all its guest work.
    let mut m = machine(Profile::GameCube, 1e9);
    upload(&mut m, &[0x7600, 0x029f, 0]);
    drop(m);
}

#[test]
fn worker_can_reenter_loader_and_execute_a_second_upload() {
    let mut m = machine(Profile::GameCube, 0.240);
    upload(&mut m, &[0x0080, 0xbeef, 0x00e0, 0x0080, 0x029f, 0x8000]);
    advance(&mut m, 299);
    assert_eq!(read(&mut m, DSP + 4, 2) & PENDING, 0);
    advance(&mut m, 300);
    assert_eq!(read(&mut m, DSP + 4, 4), 0x8071_feed);
    upload_from_loader(&mut m, &[0x00c0, 0x0080, 0x00e0, 0xfffd, 0x0021]);
    advance(&mut m, 576);
    assert_eq!(read(&mut m, DSP + 4, 4), 0x8000_beef);
    let dsp = dsp_state(&mut m);
    assert_eq!(dsp["uploads"].as_array().unwrap().len(), 2);
    assert_eq!(dsp["execution"]["irom"]["32768"]["count"], 1);
    finish_fast_dsp(&mut m).unwrap();
}
