mod common;
use common::*;
use alchemii_dsp::{Core, Event};

#[test]
fn every_condition_selects_the_expected_branch() {
    let statuses = [
        (0x00, 0x02),
        (0x02, 0x00),
        (0x00, 0x04),
        (0x02, 0x00),
        (0x00, 0x04),
        (0x04, 0x00),
        (0x00, 0x01),
        (0x01, 0x00),
        (0x00, 0x10),
        (0x10, 0x00),
        (0x10, 0x00),
        (0x00, 0x10),
        (0x00, 0x40),
        (0x40, 0x00),
        (0x02, 0x00),
        (0x00, 0x00),
    ];
    for (code, (yes, no)) in statuses.into_iter().enumerate() {
        for (status, taken) in [(yes, true), (no, false)] {
            let mut core = program(&[0x0290 | code as u16, 5]);
            core.set_status(status);
            core.step(&mut TestBus::new());
            let expected = if taken || code == 15 { 5 } else { 2 };
            assert_eq!(
                core.pc(),
                expected,
                "condition {code:X}, status {status:04X}"
            );
            assert_eq!(core.status() & FLAGS, status & FLAGS);
        }
    }
}

#[test]
fn calls_and_conditional_calls_preserve_return_addresses() {
    for (word, status, taken) in [(0x02BF, 0, true), (0x02B5, 4, true), (0x02B5, 0, false)] {
        let mut core = program(&[word, 5, 0, 0, 0, 0x02DF]);
        core.set_status(status);
        core.step(&mut TestBus::new());
        if taken {
            assert_eq!(core.pc(), 5);
            assert_eq!(core.call_stack(), [2]);
            core.step(&mut TestBus::new());
            assert_eq!(core.pc(), 2);
            assert!(core.call_stack().is_empty());
        } else {
            assert_eq!(core.pc(), 2);
            assert!(core.call_stack().is_empty());
        }
    }

    let mut core = program(&[0x171F, 0x02DF]);
    core.set_register(0, 1);
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 1);
    assert_eq!(core.call_stack(), [1]);
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 1);

    let mut core = program(&[0x1705, 0x0000]);
    core.set_register(0, 9);
    core.set_status(0);
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 1);
    core.set_status(4);
    core.set_pc(0);
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 9);
}

#[test]
fn conditional_callr_ret_and_rti_taken_paths() {
    let mut core = program(&[0x1715, 0x0000]);
    core.set_register(0, 1);
    core.set_status(4);
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 1);
    assert_eq!(core.call_stack(), [1]);

    let mut core = program(&[0x02BF, 3, 0, 0x02D5]);
    core.set_status(4);
    core.step(&mut TestBus::new());
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 2);
    assert!(core.call_stack().is_empty());

    let mut core = program(&[0, 0, 0, 0, 0, 0, 0x02F5]);
    core.set_status(0x0204);
    core.raise(3);
    core.step(&mut TestBus::new());
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 0);
    assert_eq!(core.status(), 0x0204);
}

#[test]
fn register_bloop_repeats_its_block() {
    let mut core = program(&[0x0061, 2, 0x7600, 0x0021]);
    core.set_register(1, 2);
    core.step(&mut TestBus::new());
    core.step(&mut TestBus::new());
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 3);
    assert_eq!(core.accumulator(0), 2);
    assert!(core.call_stack().is_empty());
}

#[test]
fn retcc_and_rticc_condition_false_leave_state() {
    for word in [0x02D5, 0x02F5] {
        let mut core = program(&[word]);
        core.step(&mut TestBus::new());
        assert_eq!(core.pc(), 1);
        assert!(core.call_stack().is_empty());
    }
}

#[test]
fn ifcc_skips_one_or_two_words_and_defers_exception() {
    for (status, expected_pc, expected_register) in [(0, 3, 0x1234), (4, 4, 0)] {
        let mut core = program(&[0x0274, 0x0080, 0x1234, 0x0021]);
        core.set_status(status);
        core.step(&mut TestBus::new());
        core.step(&mut TestBus::new());
        assert_eq!(core.pc(), expected_pc);
        assert_eq!(core.register(0), expected_register);
    }

    let mut core = program(&[0x0274, 0x7600, 0x0000]);
    core.step(&mut TestBus::new());
    core.set_status(1 << 9);
    core.raise(3);
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 2);
    assert_eq!(core.accumulator(0), 1);
    assert!(core.pending(3));
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 6);
}

#[test]
fn exceptions_have_enables_priority_and_rti_restores_status() {
    for level in [3, 4, 5, 7] {
        let enable = if level == 7 { 1 << 11 } else { 1 << 9 };
        let mut core = program(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        core.set_status(enable);
        core.raise(level);
        assert!(core.pending(level));
        assert_eq!(core.step(&mut TestBus::new()), Event::None);
        assert_eq!(core.pc(), level as u16 * 2);
        assert_eq!(core.call_stack(), [0]);
        assert!(!core.pending(level));
        assert_eq!(core.status() & enable, 0);

        let mut core = program(&[0]);
        core.raise(level);
        core.step(&mut TestBus::new());
        assert_eq!(core.pc(), 1);
        assert!(core.pending(level));
    }

    let mut core = program(&[0, 0, 0, 0, 0, 0, 0x02FF]);
    core.set_status(0x0601);
    core.raise(7);
    core.raise(3);
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 6);
    assert!(core.pending(7));
    assert_eq!(core.status() & (1 << 9), 0);
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 0);
    assert_eq!(core.status(), 0x0601);
    assert!(core.call_stack().is_empty());

    let mut core = Core::new();
    core.set_status(0x0a00);
    for level in [0, 1, 2, 6, 8] {
        core.raise(level);
        assert!(!core.pending(level));
    }
    assert_eq!(core.step(&mut TestBus::new()), Event::None);
    assert_eq!(core.pc(), 1);
}

#[test]
fn stack_overflow_and_underflow_wrap_and_report_register() {
    let mut core = program(&[0x1D80]);
    core.set_register(0, 0x1234);
    for expected in 1..=8 {
        assert_eq!(core.step(&mut TestBus::new()), Event::None);
        assert_eq!(core.call_stack().len(), expected);
        core.set_pc(0);
    }
    assert_eq!(
        core.step(&mut TestBus::new()),
        Event::StackRange { register: 12 }
    );
    assert_eq!(core.call_stack().len(), 8);
    assert_eq!(core.call_stack()[0], 0x1234);

    let mut core = program(&[0x1C0C]);
    assert_eq!(
        core.step(&mut TestBus::new()),
        Event::StackRange { register: 12 }
    );
    assert_eq!(core.register(0), 0);

    let mut core = program(&[0x1DA0]);
    for _ in 0..4 {
        assert_eq!(core.step(&mut TestBus::new()), Event::None);
        core.set_pc(0);
    }
    assert_eq!(
        core.step(&mut TestBus::new()),
        Event::StackRange { register: 13 }
    );
}

#[test]
fn loopi_counts_zero_one_and_two_word_bodies() {
    for (count, body, expected_pc, expected) in [
        (0, 0x0080, 3_u16, 0_i64),
        (1, 0x7600, 2, 1),
        (2, 0x7600, 2, 2),
    ] {
        let mut core = program(&[0x1000 | count, body, 0x1234, 0x0021]);
        core.step(&mut TestBus::new());
        if count == 0 {
            assert_eq!(core.pc(), expected_pc);
            assert_eq!(core.register(0), 0);
        } else {
            for _ in 0..count {
                core.step(&mut TestBus::new());
            }
            assert_eq!(core.pc(), expected_pc);
            assert_eq!(core.accumulator(0), expected);
            assert!(core.call_stack().is_empty());
        }
    }

    let mut core = program(&[0x1002, 0x0080, 0x1234, 0x0021]);
    core.step(&mut TestBus::new());
    core.step(&mut TestBus::new());
    core.step(&mut TestBus::new());
    assert_eq!(core.register(0), 0x1234);
    assert_eq!(core.pc(), 3);
}

#[test]
fn loop_register_uses_saturating_count() {
    for sxm in 0..2 {
        let mut core = program(&[0x005E, 0x7600]);
        core.set_accumulator(0, 0x1_0002_0000);
        core.set_status(sxm << 14);
        core.step(&mut TestBus::new());
        core.step(&mut TestBus::new());
        assert_eq!(core.pc(), 1);
        if sxm == 0 {
            core.step(&mut TestBus::new());
            assert_eq!(core.pc(), 2);
        }
    }
}

#[test]
fn bloop_zero_and_two_word_last_instruction() {
    let mut core = program(&[0x1100, 5, 0, 0, 0, 0, 0]);
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 6);
    assert!(core.call_stack().is_empty());

    for end in [3, 4] {
        let mut core = program(&[0x1102, end, 0x7600, 0x0080, 0x4567, 0x0021]);
        core.step(&mut TestBus::new());
        for _ in 0..4 {
            core.step(&mut TestBus::new());
        }
        assert_eq!(core.accumulator(0), 2);
        assert_eq!(core.register(0), 0x4567);
        assert_eq!(core.pc(), 5);
        assert!(core.call_stack().is_empty());
    }
}

#[test]
fn four_nested_block_loops() {
    let mut core = program(&[
        0x1102, 11, 0x1102, 10, 0x1102, 9, 0x1102, 8, 0x7600, 0x0000, 0x0000, 0x0000, 0x0021,
    ]);
    let mut steps = 0;
    while core.pc() != 12 {
        assert!(steps < 100);
        core.step(&mut TestBus::new());
        steps += 1;
    }
    assert_eq!(core.accumulator(0), 16);
    assert!(core.call_stack().is_empty());
}

#[test]
fn taken_branch_at_loop_end_is_overridden_only_while_continuing() {
    let mut core = program(&[0x1102, 2, 0x029F, 0x0050, 0x0021]);
    core.step(&mut TestBus::new());
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 2);
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 0x50);
    assert!(core.call_stack().is_empty());
}

#[test]
fn loop_atomic_ends_when_pc_leaves_the_loop_body() {
    let mut core = program(&[0x1002, 0x7600]);
    core.set_status(1 << 11);
    core.step(&mut TestBus::new());
    core.raise(7);
    core.step(&mut TestBus::new());
    core.step(&mut TestBus::new());
    assert_eq!(core.accumulator(0), 2);
    assert!(core.pending(7));
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 14);

    let mut core = program(&[0x1002, 0x1101, 4, 0x7600, 0x0000]);
    core.set_status(1 << 11);
    core.step(&mut TestBus::new());
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 3);
    core.raise(7);
    core.step(&mut TestBus::new());
    assert_eq!(core.pc(), 14);
    assert!(!core.pending(7));
}

#[test]
fn clone_is_equal_and_steps_identically_mid_loop() {
    let mut core = program(&[0x1003, 0x7600, 0x0021]);
    core.step(&mut TestBus::new());
    core.step(&mut TestBus::new());
    let mut cloned = core.clone();
    assert_eq!(cloned, core);
    assert_eq!(
        core.step(&mut TestBus::new()),
        cloned.step(&mut TestBus::new())
    );
    assert_eq!(cloned, core);
    core.step(&mut TestBus::new());
    cloned.step(&mut TestBus::new());
    assert_eq!(cloned, core);
    assert!(core.call_stack().is_empty());
}

#[test]
fn halt_rom_unassigned_and_status_bit_instructions() {
    let mut core = program(&[0x0021]);
    assert_eq!(core.step(&mut TestBus::new()), Event::Halted);
    assert_eq!(core.pc(), 1);

    let mut core = Core::new();
    core.start(0x8000);
    assert_eq!(
        core.step(&mut TestBus::new()),
        Event::Rom { address: 0x8000 }
    );
    assert_eq!(core.pc(), 0x8000);

    for word in [0x0001, 0x00A0, 0x0201] {
        let mut core = program(&[word]);
        assert_eq!(
            core.step(&mut TestBus::new()),
            Event::Unassigned { address: 0, word }
        );
        assert_eq!(core.pc(), 1);
    }

    let mut core = program(&[0x13F8, 0x12F8]);
    core.step(&mut TestBus::new());
    assert_eq!(core.status() & (1 << 6), 1 << 6);
    core.step(&mut TestBus::new());
    assert_eq!(core.status() & (1 << 6), 0);

    for word in [0x8A00, 0x8B00, 0x8C00, 0x8D00, 0x8E00, 0x8F00] {
        let mut core = program(&[word]);
        core.step(&mut TestBus::new());
        let expected = match word {
            0x8A00 | 0x8C00 | 0x8E00 => 0,
            _ => 1,
        };
        let bit = match word {
            0x8A00 | 0x8B00 => 13,
            0x8C00 | 0x8D00 => 15,
            _ => 14,
        };
        assert_eq!(core.status() & (1 << bit), expected << bit);
    }
}

#[test]
fn subarn_negates_the_full_signed_index() {
    let mut core = program(&[0x000c]);
    core.set_register(0, 0x4000);
    core.set_register(4, 0x8000);
    core.step(&mut TestBus::new());
    assert_eq!(core.register(0), 0xc000);
}

#[test]
fn iram_prefix_reports_a_slot_left_to_step() {
    // NOP, NOP, LR $ax0.l from an IFX register, NOP, HALT.
    let mut core = program(&[0x0000, 0x0000, 0x00d8, 0xffce, 0x0000, 0x0021]);
    let mut bus = TestBus::new();
    // A prefix only runs decoded slots, and the first step decodes IRAM.
    assert_eq!(
        core.run_iram_prefix(&mut bus, 10, u16::MAX, |_: &Core| true),
        (0, 0, Event::None, true)
    );
    assert_eq!(core.step(&mut bus), Event::None);
    assert_eq!(
        core.run_iram_prefix(&mut bus, 10, u16::MAX, |_: &Core| true),
        (1, 1, Event::None, true)
    );
    // Another prefix would run nothing before the IFX read is stepped.
    assert_eq!(
        core.run_iram_prefix(&mut bus, 10, u16::MAX, |_: &Core| true),
        (0, 2, Event::None, true)
    );
    bus.registers[0xce] = 0x1234;
    assert_eq!(core.step(&mut bus), Event::None);
    assert_eq!(core.register(24), 0x1234);
    // A run that ends at its limit leaves nothing pending.
    assert_eq!(
        core.run_iram_prefix(&mut bus, 1, u16::MAX, |_: &Core| true),
        (1, 4, Event::None, false)
    );
    assert_eq!(
        core.run_iram_prefix(&mut bus, 10, u16::MAX, |_: &Core| true),
        (0, 5, Event::None, true)
    );
}
