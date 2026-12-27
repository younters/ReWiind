mod common;
use alchemii_dsp::{Bus, Core};

struct SilentBus([u16; 256]);

impl Bus for SilentBus {
    fn read_register(&mut self, address: u16) -> u16 {
        self.0[(address - 0xFF00) as usize]
    }

    fn write_register(&mut self, address: u16, value: u16) {
        self.0[(address - 0xFF00) as usize] = value;
    }
}

fn random(state: &mut u64) -> u16 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    (*state >> 32) as u16
}

#[test]
fn deterministic_random_programs_run_200000_steps_without_panicking() {
    let mut state = 0x4D59_5DF4_D0F3_3173;
    let mut bus = SilentBus([0; 256]);
    let mut steps = 0;
    for program in 0..4 {
        let mut core = Core::new();
        for word in core.instruction_memory_mut() {
            *word = random(&mut state);
        }
        for word in &mut core.data_memory_mut()[..512] {
            *word = random(&mut state);
        }
        for index in 0..32 {
            core.set_register(index, random(&mut state));
        }
        core.set_accumulator(0, random(&mut state) as i64);
        core.set_accumulator(1, (random(&mut state) as i64) << 24);
        core.start(random(&mut state) & 0x0FFF);
        for step in 0..50_000 {
            core.step(&mut bus);
            steps += 1;
            if step % 251 == 0 {
                core.raise((1 + random(&mut state) % 7) as u8);
            }
            if step % 4096 == 4095 {
                core.set_pc(random(&mut state) & 0x0FFF);
                core.set_status(random(&mut state));
            }
        }
        assert_eq!(core.clone(), core, "program {program}");
    }
    assert_eq!(steps, 200_000);
}

#[test]
fn out_of_range_public_indices_are_conservative() {
    let mut core = Core::new();
    core.set_register(32, 0xFFFF);
    core.set_register(255, 0xFFFF);
    assert_eq!(core.register(32), 0);
    assert_eq!(core.register(255), 0);
    core.set_accumulator(2, 123);
    assert_eq!(core.accumulator(2), 0);
    core.raise(200);
    assert!(!core.pending(200));
}

#[test]
fn trials_restore_the_processor_exactly() {
    let mut state = 0x1234_5678_9abc_def0;
    for program in 0..4 {
        let mut core = Core::new();
        for word in core.instruction_memory_mut() {
            *word = random(&mut state);
        }
        for word in core.data_memory_mut() {
            *word = random(&mut state);
        }
        core.start(random(&mut state) & 0x0FFF);
        let mut bus = SilentBus([0; 256]);
        for round in 0..200 {
            let before = core.clone();
            let trial = core.begin_trial();
            let mut trial_bus = SilentBus(bus.0);
            for _ in 0..(random(&mut state) % 300) {
                core.step(&mut trial_bus);
            }
            core.end_trial(trial);
            assert_eq!(core, before, "program {program} round {round}");
            for _ in 0..(random(&mut state) % 50) {
                core.step(&mut bus);
            }
        }
    }
}

#[test]
fn an_adopted_trial_equals_stepping_and_rewinding_undoes_one_step() {
    let mut state = 0x0fed_cba9_8765_4321;
    for program in 0..4 {
        let mut core = Core::new();
        for word in core.instruction_memory_mut() {
            *word = random(&mut state);
        }
        for word in core.data_memory_mut() {
            *word = random(&mut state);
        }
        core.start(random(&mut state) & 0x0FFF);
        for round in 0..200 {
            let steps = random(&mut state) % 300;
            // The reference: the same steps run outside any trial.
            let mut stepped = core.clone();
            let mut bus = SilentBus([0; 256]);
            for _ in 0..steps {
                stepped.step(&mut bus);
            }
            let trial = core.begin_trial();
            let mut trial_bus = SilentBus([0; 256]);
            for _ in 0..steps {
                core.step(&mut trial_bus);
            }
            // One more step, undone: the outcome is that of `steps` steps.
            let mark = core.trial_mark();
            core.step(&mut trial_bus);
            core.rewind(&mark);
            let outcome = core.trial_outcome();
            core.end_trial(trial);
            core.adopt(&outcome);
            assert_eq!(core, stepped, "program {program} round {round}");
        }
    }
}
