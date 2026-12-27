use super::*;
use crate::{Config, NullBus, Profile};

const ENTRY: u32 = 0x2000;
const RETURN: u32 = 0x1000;

fn d(op: u32, rt: u32, ra: u32, imm: i16) -> u32 {
    (op << 26) | (rt << 21) | (ra << 16) | u32::from(imm as u16)
}

fn bc(bo: u32, bi: u32, disp: i16) -> u32 {
    (16 << 26) | (bo << 21) | (bi << 16) | (u32::from(disp as u16) & !3)
}

fn mtctr(reg: u32) -> u32 {
    0x7c09_03a6 | (reg << 21)
}

fn program(profile: Profile, words: &[u32]) -> Machine {
    let mut m = Machine::new(Config::new(profile), NullBus);
    m.map_boot_memory();
    replace(&mut m, ENTRY, words);
    m.set_library_shortcuts(true);
    m.cpu.gpr = std::array::from_fn(|i| (0x1234_5678_u32).rotate_right(i as u32));
    m.cpu.fpr = std::array::from_fn(|i| [i as u64, !i as u64]);
    m.cpu.cr = 0x69ab_dc24;
    m.cpu.xer = ppc::XER_SO;
    m.cpu.fpscr = 0x1180_0002;
    m
}

fn replace(m: &mut Machine, at: u32, words: &[u32]) {
    m.write_physical(
        at,
        &words
            .iter()
            .flat_map(|w| w.to_be_bytes())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let end = at + (words.len() as u32) * 4;
    for pc in (at..end).step_by(4) {
        m.fetch(pc).unwrap();
    }
}

fn call(m: &mut Machine, args: [u32; 3], limit: u64) -> bool {
    m.cpu.pc = ENTRY;
    m.cpu.lr = RETURN;
    m.cpu.gpr[3..6].copy_from_slice(&args);
    m.refresh_limits(limit);
    m.try_library(limit, false, false)
}

fn report(m: &Machine) -> &EntryReport {
    &m.library.as_ref().unwrap().report.entries[&ENTRY]
}

fn fill_words(pointer: u32) -> [u32; 7] {
    [
        d(11, 0, 5, 0), // cmpwi r5,0
        bc(12, 2, 20),
        d(14, pointer, 3, -1),
        mtctr(5),
        d(39, 4, pointer, 1), // stbu r4,1(pointer)
        bc(16, 0, -4),
        0x4e80_0020,
    ]
}

#[test]
fn fills_and_in_bounds_guards() {
    let mut m = program(Profile::Wii, &fill_words(6));
    m.cpu.msr = ppc::MSR_DR;
    for size in [2, 31, 32, 33, 250] {
        m.write_physical(0x1000_9000, &[0x55; 255]).unwrap();
        assert!(call(&mut m, [0x9000_9001, 0xabc0_00a7, size], u64::MAX));
        assert_eq!(m.ram(0x1000_9000, 1), Some(&[0x55][..]));
        assert_eq!(
            m.ram(0x1000_9001, size as usize),
            Some(vec![0xa7; size as usize].as_slice())
        );
        assert_eq!(m.ram(0x1000_9001 + size, 1), Some(&[0x55][..]));
    }
    assert_eq!(report(&m).native.calls, 2);
    assert_eq!(report(&m).shadow_mismatches, 0);
    assert!(!call(&mut m, [0x93ff_ffff, 7, 2], u64::MAX));
    assert_eq!(report(&m).fallbacks["access_or_alignment"], 1);
    m.stop_pc = Some(ENTRY + 16);
    assert!(!call(&mut m, [0x9000_9000, 7, 3], u64::MAX));
    assert_eq!(report(&m).fallbacks["event_or_observation_bound"], 1);
}

#[test]
fn returning_to_a_qualified_mapping_needs_no_shadow() {
    let mut m = program(Profile::Wii, &fill_words(6));
    m.cpu.msr = ppc::MSR_DR;
    // The destination alternates between the cached and the uncached view of MEM2, two
    // domains.
    for call_index in 0..40u32 {
        let view = if call_index % 2 == 1 { 0x4000_0000 } else { 0 };
        let (destination, size) = (0x9000_9001 + view + call_index % 5, 20 + call_index % 3);
        m.write_physical(0x1000_9000, &[0x55; 64]).unwrap();
        assert!(call(&mut m, [destination, 0xabc0_00a7, size], u64::MAX));
        let physical = destination & 0x1fff_ffff;
        assert_eq!(m.ram(physical - 1, 1), Some(&[0x55][..]));
        assert_eq!(
            m.ram(physical, size as usize),
            Some(vec![0xa7; size as usize].as_slice())
        );
        assert_eq!(m.ram(physical + size, 1), Some(&[0x55][..]));
    }
    assert_eq!(report(&m).periodic_shadow.calls, 0);
    assert_eq!(report(&m).initial_shadow.calls, 6);
    assert_eq!(report(&m).native.calls, 34);
    assert_eq!(report(&m).shadow_mismatches, 0);
}

#[test]
fn copy_guards_use_physical_overlap_in_mem2() {
    let words = [
        0x7c04_1840,   // cmplw r4,r3
        bc(12, 0, 32), // if source is lower, use the backward loop
        d(14, 6, 3, -1),
        d(14, 7, 4, -1),
        mtctr(5),
        d(35, 8, 7, 1),
        d(39, 8, 6, 1),
        bc(16, 0, -8),
        0x4e80_0020,
        0x7cc3_2a14,
        0x7ce4_2a14, // add r6,r3,r5; add r7,r4,r5
        mtctr(5),
        d(35, 8, 7, -1),
        d(39, 8, 6, -1),
        bc(16, 0, -8),
        0x4e80_0020,
    ];
    let mut m = program(Profile::Wii, &words);
    m.cpu.msr = ppc::MSR_DR;
    for size in [2, 4, 6, 8] {
        m.write_physical(0x1000_9000, b"abcdefghijk").unwrap();
        assert!(call(&mut m, [0x9000_9000, 0xd000_9001, size], u64::MAX));
        assert_eq!(
            m.ram(0x1000_9000, size as usize),
            Some(&b"bcdefghi"[..size as usize])
        );
    }
    assert_eq!(report(&m).native.calls, 1);
    assert!(!call(&mut m, [0x9000_9001, 0xd000_9000, 4], u64::MAX));
    assert_eq!(report(&m).fallbacks["physical_overlap"], 1);
}

#[test]
fn compare_uses_unsigned_first_difference_and_does_not_require_unused_suffix() {
    let words = [
        mtctr(5),
        d(14, 6, 3, -1),
        d(14, 7, 4, -1),
        d(35, 8, 6, 1),
        d(35, 9, 7, 1),
        0x7c08_4840, // cmplw r8,r9
        bc(4, 2, 16),
        bc(16, 0, -16),
        d(14, 3, 0, 0),
        0x4e80_0020,
        0x7c69_4050, // subf r3,r9,r8
        0x4e80_0020,
    ];
    let mut m = program(Profile::Wii, &words);
    m.cpu.msr = ppc::MSR_DR;
    m.write_physical(0x13ff_ffff, &[0xc0]).unwrap();
    m.write_physical(0x1000_9000, &[0x22; 16]).unwrap();
    for size in [11, 12, 13, 14] {
        assert!(call(&mut m, [0x93ff_ffff, 0x9000_9000, size], u64::MAX));
        assert_eq!(m.cpu.gpr[3], 0xc0 - 0x22);
    }
    assert_eq!(report(&m).native.examined, 1);
    assert_eq!(report(&m).shadow_mismatches, 0);
}

#[test]
fn a_one_direction_copy_requires_disjoint_physical_spans() {
    let words = [
        d(14, 6, 3, -1),
        d(14, 7, 4, -1),
        mtctr(5),
        d(35, 8, 7, 1),
        d(39, 8, 6, 1),
        bc(16, 0, -8),
        0x4e80_0020,
    ];
    let mut m = program(Profile::Wii, &words);
    m.cpu.msr = ppc::MSR_DR;
    m.write_physical(0x1000_9008, b"01234567").unwrap();
    for size in [2, 4, 6, 8] {
        assert!(call(&mut m, [0x9000_9000, 0xd000_9008, size], u64::MAX));
        assert_eq!(
            m.ram(0x1000_9000, size as usize),
            Some(&b"01234567"[..size as usize])
        );
    }
    assert_eq!(report(&m).native.calls, 1);
    assert!(!call(&mut m, [0x9000_9000, 0xd000_9001, 8], u64::MAX));
    assert_eq!(report(&m).fallbacks["physical_overlap"], 1);
}

#[test]
fn emission_marks_only_structurally_valid_entries() {
    let mut words = fill_words(9).to_vec();
    let rejected = words.len();
    let mut wrong = fill_words(9);
    wrong[4] = d(14, 9, 9, 31);
    words.extend(wrong);
    for base in [0, 0x8000_2000] {
        assert_eq!(
            library_entry_candidates(
                base,
                words.len(),
                |slot| words.get(slot).copied(),
                [0, rejected],
                true
            ),
            [(0, LIBRARY_MEMORY)]
        );
    }
}

#[test]
fn exact_entry_abi_preserves_the_reserved_gate_without_enabling_it() {
    let words = [
        mtctr(4),
        (31 << 26) | (3 << 11) | (86 << 1),
        d(14, 3, 3, 32),
        bc(16, 0, -8),
        0x4e80_0020,
    ];
    let entries = |exact| library_entry_candidates(0, words.len(), |i| Some(words[i]), [0], exact);
    assert_eq!(entries(true), [(0, RESERVED_ENTRY)]);
    assert!(entries(false).is_empty());
    let m = program(Profile::GameCube, &words);
    assert_eq!(m.library_options & RESERVED_ENTRY, 0);
}

#[test]
fn rejected_entry_survives_invalidation_of_an_unrelated_line() {
    let mut m = program(Profile::GameCube, &[0x4e80_0020]);
    assert!(!call(&mut m, [0x8000, 5, 0], u64::MAX));
    assert!(!call(&mut m, [0x8000, 6, 0], u64::MAX));
    m.invalidate(0x7000).unwrap();
    assert!(!call(&mut m, [0x8000, 7, 0], u64::MAX));
    let stats = &m.library.as_ref().unwrap().report;
    assert_eq!(stats.structural_rejections, 1);
    assert_eq!(stats.shortcut_dispatches, 3);

    m.invalidate(ENTRY).unwrap();
    replace(&mut m, ENTRY, &fill_words(6));
    assert!(call(&mut m, [0x8000, 7, 100], u64::MAX));
    assert_eq!(m.library.as_ref().unwrap().report.recognised_entries, 1);
}

#[test]
fn input_failures_track_the_registers_that_feed_the_fill() {
    let mut words = fill_words(6);
    words[4] = d(39, 8, 6, 1);
    let mut m = program(Profile::GameCube, &words);
    let args = [0x8000, 0x33, 16];
    m.cpu.gpr[8] = 0x44;
    assert!(!call(&mut m, args, u64::MAX));
    m.cpu.gpr[6] ^= u32::MAX; // overwritten by the prefix
    assert!(!call(&mut m, args, u64::MAX));
    let stats = &m.library.as_ref().unwrap().report;
    assert_eq!(stats.memoized_fallbacks["unresolved_inputs_or_outputs"], 1);
    m.cpu.gpr[8] = 0x33;
    assert!(call(&mut m, args, u64::MAX));
    assert_eq!(m.ram(0x8000, 16), Some(&[0x33; 16][..]));
}

#[test]
fn a_memoized_unseen_domain_can_still_qualify() {
    let mut m = program(Profile::GameCube, &fill_words(6));
    let args = [0x8000, 0x33, 16];
    for _ in 0..3 {
        assert!(call(&mut m, args, u64::MAX));
    }
    assert!(!call(&mut m, args, u64::MAX));
    assert!(!call(&mut m, args, u64::MAX));
    assert_eq!(
        m.library.as_ref().unwrap().report.memoized_fallbacks["unseen_domain"],
        1
    );
    assert!(call(&mut m, [0x8001, 0x33, 16], u64::MAX));
    assert!(call(&mut m, args, u64::MAX));
    assert_eq!(report(&m).native.calls, 1);
}

#[test]
fn short_calls_leave_the_entry_state_for_translated_execution() {
    let mut m = program(Profile::GameCube, &fill_words(6));
    m.cpu.pc = ENTRY;
    m.cpu.lr = RETURN;
    m.cpu.gpr[3..6].copy_from_slice(&[0x8000, 0x55, 32]);
    m.refresh_limits(u64::MAX);
    let before = m.cpu.clone();
    assert!(!m.try_library_entry(u64::MAX));
    assert_eq!(m.cpu, before);
    assert_eq!(m.time, 0);
    assert_eq!(report(&m).fallbacks["below_break_even"], 1);
}

#[test]
fn whole_range_translation_respects_bat_priority() {
    let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
    m.cpu.msr = ppc::MSR_DR;
    // The first DBAT overrides the upper half of the second DBAT.
    m.cpu.spr[536..540].copy_from_slice(&[0x8002_0002, 0x0008_0002, 0x8000_0006, 2]);
    let mut spans = Vec::new();
    assert_eq!(
        m.library_span(&mut spans, 0x8000_8000, 0x20000, true),
        Err(Reason::Access)
    );
    spans.clear();
    m.cpu.spr[537] = 0x0002_0002;
    assert_eq!(
        m.library_span(&mut spans, 0x8000_8000, 0x20000, true),
        Ok(0x8000)
    );
}

#[test]
fn an_icbi_looks_only_at_what_was_proved_from_its_line() {
    let mut owners = LineOwners::default();
    owners.add(1, [0x100, 0x104, 0x11c, 0x120].into_iter());
    owners.add(2, [0x13c, 0x120, 0x200].into_iter());
    owners.add(1, [0x120, 0x100].into_iter());
    assert!(owners.take(0x140).is_empty());
    assert_eq!(owners.take(0x120), [1, 2]);
    assert!(owners.take(0x120).is_empty());
    assert_eq!(owners.take(0x100), [1]);
    assert_eq!(owners.take(0x200), [2]);

    let mut m = program(Profile::GameCube, &[0x4e80_0020]);
    assert!(!call(&mut m, [0x8000, 5, 0], u64::MAX));
    for line in 0..50 {
        m.invalidate(0x7000 + line * 32).unwrap();
    }
    assert_eq!(m.library.as_ref().unwrap().checked, 0);
    // Forgotten with its line and proved again, as often as that happens.
    for proofs in 2..5 {
        m.invalidate(ENTRY).unwrap();
        assert!(!call(&mut m, [0x8000, 5, 0], u64::MAX));
        let library = m.library.as_ref().unwrap();
        assert_eq!(library.report.structural_rejections, proofs);
        assert_eq!(library.checked, proofs - 1);
    }
}

#[test]
fn an_entry_mapped_to_other_code_depends_on_that_code() {
    const ELSEWHERE: u32 = 0x2_0000;
    let mut m = program(Profile::GameCube, &fill_words(6));
    replace(&mut m, ELSEWHERE + ENTRY, &[0x4e80_0020; 7]);
    let map = |m: &mut Machine, to: u32| {
        State::write_spr(m, 528, 2).unwrap();
        State::write_spr(m, 529, to | 2).unwrap();
        m.cpu.msr |= ppc::MSR_IR;
    };
    let args = [0x8000, 7, 100];
    map(&mut m, 0);
    assert!(call(&mut m, args, u64::MAX));
    map(&mut m, ELSEWHERE);
    assert!(!call(&mut m, args, u64::MAX));
    // The code there now becomes the fill as well.
    m.cpu.msr &= !ppc::MSR_IR;
    for line in [ENTRY, ENTRY + 32] {
        m.invalidate(ELSEWHERE + line).unwrap();
    }
    replace(&mut m, ELSEWHERE + ENTRY, &fill_words(6));
    map(&mut m, ELSEWHERE);
    assert!(call(&mut m, args, u64::MAX));
}

fn single(d: u32, a: u32, b: u32, c: u32, xo: u32) -> u32 {
    (59 << 26) | (d << 21) | (a << 16) | (b << 11) | (c << 6) | (xo << 1)
}

/// A routine of our own that places a cursor (spec 03c §1, "Cursor gain"): r3 the result, r4 the
/// position, r5 the rectangle, f1 the ratio, constants behind r13.
fn cursor_words() -> Vec<u32> {
    let times = |d, a, c| single(d, a, 0, c, 25);
    vec![
        d(48, 2, 5, 12),
        d(48, 3, 5, 4),
        single(2, 2, 3, 0, 20),
        d(48, 4, 13, 0x10),
        times(2, 2, 4),
        d(48, 5, 13, 0x14),
        times(2, 2, 5),
        d(48, 6, 4, 0),
        d(48, 7, 4, 4),
        times(7, 2, 7),
        d(48, 8, 13, 0x18),
        times(6, 6, 8),
        times(6, 6, 1),
        times(6, 6, 2),
        d(52, 6, 3, 0),
        d(52, 7, 3, 4),
        0x4e80_0020,
    ]
}

#[test]
fn a_cursor_routine_is_known_by_its_products_and_only_looked_at() {
    let find = |words: &[u32], exact| {
        library_entry_candidates(0, words.len(), |i| words.get(i).copied(), [0], exact)
    };
    let words = cursor_words();
    assert_eq!(find(&words, false), [(0, LIBRARY_LOOKS)]);
    assert!(find(&words, true).is_empty());
    for (at, word) in [
        // The sum of top and bottom, x where y belongs, the height without its top, a second
        // result elsewhere, a way out half way, and the ratio on both axes.
        (2, single(2, 2, 3, 0, 21)),
        (8, d(48, 7, 4, 0)),
        (2, single(2, 2, 2, 0, 20)),
        (15, d(52, 7, 6, 4)),
        (9, bc(12, 2, 8)),
        (6, single(2, 2, 0, 1, 25)),
    ] {
        let mut words = words.clone();
        words[at] = word;
        assert!(find(&words, false).is_empty(), "{at}");
    }

    let mut m = program(Profile::Wii, &words);
    m.cpu.msr = ppc::MSR_DR;
    let floats = |m: &mut Machine, at: u32, values: &[f32]| {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_be_bytes()).collect();
        m.write_physical(at, &bytes).unwrap();
    };
    m.cpu.gpr[13] = 0x8000_9000;
    m.cpu.fpr[1][0] = 1.1f64.to_bits();
    floats(&mut m, 0x9010, &[0.5, 1.2, 0.908]);
    floats(&mut m, 0xa000, &[0.25, -0.5]);
    floats(&mut m, 0xa010, &[-304., 228., 304., -228.]);
    let before = m.cpu.clone();
    assert!(!call(
        &mut m,
        [0x8000_a020, 0x8000_a000, 0x8000_a010],
        u64::MAX
    ));
    assert_eq!(m.cpu.fpr, before.fpr);
    let looked = |m: &Machine| {
        let library = m.library.as_ref().unwrap();
        let cursor = &library.candidates.entries[&ENTRY].candidate.cursor;
        cursor.as_ref().unwrap().call(m)
    };
    assert_eq!(
        looked(&m),
        Some(CursorCall {
            position: [0.25, -0.5],
            ratio: 1.1,
            size: [608., 456.]
        })
    );
    // The same products with other constants are another routine.
    floats(&mut m, 0x9014, &[1.3]);
    assert_eq!(looked(&m), None);
}
