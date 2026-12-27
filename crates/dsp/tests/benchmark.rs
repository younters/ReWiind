use alchemii_dsp::{Bus, Core, Event};
use std::hint::black_box;
use std::time::Instant;

struct BenchBus([u16; 256]);

impl Bus for BenchBus {
    fn read_register(&mut self, address: u16) -> u16 {
        self.0[(address - 0xFF00) as usize]
    }

    fn write_register(&mut self, address: u16, value: u16) {
        self.0[(address - 0xFF00) as usize] = value;
    }
}

#[test]
#[ignore]
fn mixed_loop_20_million_steps() {
    let mut core = Core::new();
    core.instruction_memory_mut()[..9].copy_from_slice(&[
        0x11FA, 6,      // BLOOPI 250, 6
        0x94C3, // MULAC ac0 + 'LDAX ax0, @ar0
        0x94C7, // MULAC ac0 + 'LDAXN ax0, @ar0
        0x0294, 2,      // JNZ 2
        0x0000, // loop end
        0x029F, 0, // JMP 0
    ]);
    core.set_register(24, 3);
    core.set_register(26, 5);
    core.set_register(25, 7);
    core.set_register(27, 11);
    core.start(0);
    let mut bus = BenchBus([0; 256]);
    let started = Instant::now();
    for _ in 0..20_000_000 {
        core.step(&mut bus);
    }
    let elapsed = started.elapsed();
    black_box(&mut core);
    black_box(&mut bus);
    let seconds = elapsed.as_secs_f64();
    println!(
        "20,000,000 steps in {elapsed:?}: {:.0} steps/second",
        20_000_000.0 / seconds
    );
}

#[test]
#[ignore]
fn parallel_madd_ld_20_million_steps() {
    const STEPS: u64 = 20_000_000;
    let mut core = Core::new();
    core.instruction_memory_mut()[..7].copy_from_slice(&[
        0x11fa, 4,      // BLOOPI 250, 4
        0xf2c0, // MADD ax0 + 'LD ax0.l, ax1.l, @ar0
        0xf3d0, // MADD ax1 + 'LD ax0.l, ax1.h, @ar0
        0xf2e0, // MADD ax0 + 'LD ax0.h, ax1.l, @ar0
        0x029f, 0, // JMP 0
    ]);
    core.start(0);
    core.set_register(3, 32);
    core.set_register(8, 63);
    core.set_register(11, 63);
    for (index, value) in core.data_memory_mut()[..64].iter_mut().enumerate() {
        *value = (index as u16).wrapping_mul(0x1234);
    }
    let mut bus = BenchBus([0; 256]);
    assert_eq!(core.step(&mut bus), Event::None); // Warm the decode cache.
    let started = Instant::now();
    for _ in 0..STEPS {
        core.step(&mut bus);
    }
    let elapsed = started.elapsed();
    black_box(&mut core);
    black_box(&mut bus);
    println!(
        "parallel MADD + LD: {STEPS} steps in {elapsed:?}: {:.0} steps/second",
        STEPS as f64 / elapsed.as_secs_f64()
    );
}

// Runs an IRAM program through `run_iram_prefix` the way a dry-run trial does: limits
// of 128 slots and an edge filter that sees every backward edge. `PREFIX_STEPS` sets
// the number of slots.
fn prefix_benchmark(name: &str, program: &[u16], setup: impl FnOnce(&mut Core)) {
    let steps: u64 = std::env::var("PREFIX_STEPS")
        .ok()
        .and_then(|steps| steps.parse().ok())
        .unwrap_or(20_000_000);
    let mut core = Core::new();
    core.instruction_memory_mut()[..program.len()].copy_from_slice(program);
    core.start(0);
    for register in 8..12 {
        core.set_register(register, 63);
    }
    setup(&mut core);
    let mut bus = BenchBus([0; 256]);
    let mut done = 0_u64;
    let mut edges = 0_u64;
    let started = Instant::now();
    while done < steps {
        let (ran, _, event, stopped) = core.run_iram_prefix(&mut bus, 128, u16::MAX, |_: &Core| {
            edges += 1;
            false
        });
        assert_eq!(event, Event::None);
        done += u64::from(ran);
        // Step a slot the prefix cannot run, as the trial loop does.
        if ran == 0 || stopped {
            assert_eq!(core.step(&mut bus), Event::None);
            done += 1;
        }
    }
    let elapsed = started.elapsed();
    black_box(&mut core);
    println!(
        "{name}: {done} prefix slots ({edges} edges) in {elapsed:?}: {:.2} ns/slot",
        elapsed.as_nanos() as f64 / done as f64
    );
}

#[test]
#[ignore]
fn prefix_nops() {
    // The CMP keeps the loop from having the shape of a polling loop.
    let mut program = vec![0x8200];
    program.extend([0; 29]);
    program.extend([0x029f, 0]); // JMP 0
    prefix_benchmark("nops", &program, |_| {});
}

#[test]
#[ignore]
fn prefix_loop_fill() {
    prefix_benchmark(
        "loop fill",
        &[
            0x10ff, // LOOPI 255
            0x1b5e, // SRRI @ar2, $ac0.m
            0x029f, 0, // JMP 0
        ],
        |_| {},
    );
}

#[test]
#[ignore]
fn prefix_bloop_mulac() {
    prefix_benchmark(
        "bloop mulac/ldax",
        &[
            0x11fa, 3,      // BLOOPI 250, 3
            0x94c3, // MULAC ac0 + 'LDAX ax0, @ar0
            0x94c7, // MULAC ac0 + 'LDAXN ax0, @ar0
            0x029f, 0, // JMP 0
        ],
        |_| {},
    );
}

#[test]
#[ignore]
fn prefix_bloop_madd() {
    prefix_benchmark(
        "bloop madd/ld",
        &[
            0x11fa, 4,      // BLOOPI 250, 4
            0xf2c0, // MADD ax0 + 'LD ax0.l, ax1.l, @ar0
            0xf3d0, // MADD ax1 + 'LD ax0.l, ax1.h, @ar0
            0xf2e0, // MADD ax0 + 'LD ax0.h, ax1.l, @ar0
            0x029f, 0, // JMP 0
        ],
        |core| core.set_register(3, 32),
    );
}

#[test]
#[ignore]
fn prefix_straight_block() {
    prefix_benchmark(
        "straight block with jump",
        &[
            0x8100, // CLR ac0
            0x8900, // CLR ac1
            0x1fc3, // MRR ac0.m, ar3
            0xa000, // MULX ax0.l, ax1.l
            0x4c00, // ADD ac0, ac1
            0xf2c0, // MADD ax0 + 'LD ax0.l, ax1.l, @ar0
            0x7c00, // NEG ac0
            0x1a00, // SRR @ar0, ar0
            0x6800, // MOVAX ac0, ax0
            0x9400, // MULAC ax0, ac0
            0xb000, // MULX ax0.h, ax1.l
            0x0081, 0x0010, // LRI ar1, 0x10
            0x5c18, // SUB ac0, ac1 + 'MV
            0x0400, // ADDIS ac0, 0
            0x029f, 0, // JMP 0
        ],
        |_| {},
    );
}
