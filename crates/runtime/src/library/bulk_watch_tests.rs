//! Spec 05b §2.1/§2.2: host copies and fills taking their watch hooks a block at a time
//! (`Output::watch_in_block_order`) leave the watch state the per-store replay leaves, and
//! fall back to that replay where they must. Each case sets up the same watches on two
//! machines with the per-store replay, then makes the same copy or fill on both, one of them
//! taking the hooks a block at a time.

use crate::{Config, Machine, NullBus, Profile, RenderMode};

struct Discard;

impl crate::rendering::Sink for Discard {
    fn submit(&mut self, _: crate::rendering::Command) {}
}

const MEM1: u32 = 0x0040_0000;
const MEM2: u32 = 0x1020_0000;
/// The watched area set up from a base: a little over three 4 KiB pages.
const AREA: u32 = 0x3400;

/// What is near the stores besides the watches.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Extra {
    None,
    /// A pending copy beside the span, within `DISARM_REACH` of its last block.
    CopyNearby,
    /// Pending copies before and after the area, so that the span is within the copy extent.
    CopiesFar,
    Provenance,
}

fn output(m: &mut Machine) -> &mut crate::gfx::output::Output {
    m.render_output.as_deref_mut().unwrap()
}

/// Watches of every kind around `base`, made by per-store hooks.
fn machine(base: u32, extra: Extra, span: (u32, u32)) -> Machine {
    let mut m = Machine::new(Config::new(Profile::Wii), NullBus);
    m.set_render_sink(RenderMode::Mirror, Discard);
    output(&mut m).ram.bulk = false;
    // Texture blocks, which runs stamp ahead, over all but the end of the area, but for
    // three blocks with old stamps: the blocks within reach of those stay armed. Unwatched
    // blocks at the end of the area have old stamps too.
    output(&mut m).watch_texture_for_test(base, 0x1400);
    output(&mut m).watch_texture_for_test(base + 0x1460, (AREA - 0x200 - 0x1460) as usize);
    // A copy destination (sticky) inside, starting and ending mid-block.
    output(&mut m).ram.range(base + 0x805, 200);
    // A watched block alone past the area's end, with unwatched blocks between.
    output(&mut m).ram.range(base + AREA + 0x40, 4);
    match extra {
        Extra::None => {}
        Extra::CopyNearby => {
            let after = (base + span.1).next_multiple_of(32) + 64;
            output(&mut m).add_pending_copy_for_test(after, 64);
        }
        Extra::CopiesFar => {
            output(&mut m).add_pending_copy_for_test(base - 0x4000, 64);
            output(&mut m).add_pending_copy_for_test(base + 0x10000, 64);
        }
        Extra::Provenance => output(&mut m).record_provenance_for_test(),
    }
    // Blocks stamped and disarmed already in this epoch, by a byte store each...
    for at in (0x2400..0x2440).step_by(32) {
        m.copy_loop_store(base + 0x8000, base + at, 1, false);
    }
    // A range write stamping unwatched blocks past the texture with this epoch.
    output(&mut m).ram.write(base + AREA - 0x210, 0x30);
    m
}

/// The watch state stores change, with the disarmed words in the order they were added.
fn state(m: &mut Machine) -> (Vec<u64>, Vec<u32>) {
    let ram = &output(m).ram;
    (
        ram.fingerprint_for_test(),
        ram.disarmed_words_for_test().to_vec(),
    )
}

#[derive(Clone, Copy)]
enum Op<'a> {
    Copy {
        descending: bool,
    },
    Fill {
        pieces: &'a [(u16, u8)],
        descending: bool,
    },
}

/// Make `op` over `start..end` from `base` on two machines, per store and a block at a
/// time, and compare. Returns whether the second took the hooks itself.
fn check(base: u32, extra: Extra, (start, end): (u32, u32), op: Op, label: &str) -> bool {
    let mut stores = machine(base, extra, (start, end));
    let mut blocks = machine(base, extra, (start, end));
    assert_eq!(state(&mut stores), state(&mut blocks), "{label}: the setup");
    output(&mut blocks).ram.bulk = true;
    let before = state(&mut stores);
    for m in [&mut stores, &mut blocks] {
        match op {
            Op::Copy { descending } => {
                m.copy_loop_store(base + 0x8000, base + start, end - start, descending)
            }
            Op::Fill { pieces, descending } => {
                let period: usize = pieces.iter().map(|&(_, width)| usize::from(width)).sum();
                let pattern: Vec<u8> = (0..period).map(|i| (i * 17 + 3) as u8).collect();
                m.fill_loop_store(base + start, end - start, &pattern, pieces, descending);
            }
        }
    }
    let after = state(&mut stores);
    assert_ne!(after, before, "{label}: the stores hooked");
    assert_eq!(state(&mut blocks), after, "{label}: watch state");
    assert_eq!(
        blocks.ram_backing(base + start, (end - start) as usize),
        stores.ram_backing(base + start, (end - start) as usize),
        "{label}: bytes"
    );
    output(&mut blocks).ram.bulk_taken != 0
}

/// Spans from the area's base: mid-block ends, page and 64-block word crossings, one block,
/// whole pages, and past the watched end.
const SPANS: &[(u32, u32)] = &[
    (0x10, 0x3000 - 0x30),
    (0x7e0, 0x1830),
    (0x1000, 0x2000),
    (0x33, 0x3b),
    (0x0, 0x40),
    (0x2380, 0x2500),
    (0x2f00, AREA + 0x100),
    (0xff8, 0x1008),
];

#[test]
fn byte_copies_take_the_hooks_a_block_at_a_time() {
    for base in [MEM1, MEM2] {
        for &span in SPANS {
            for descending in [false, true] {
                let label = format!("copy {base:#x} {span:x?} descending {descending}");
                let op = Op::Copy { descending };
                assert!(check(base, Extra::None, span, op, &label), "{label}");
                assert!(check(base, Extra::CopiesFar, span, op, &label), "{label}");
            }
        }
    }
}

/// Fill pieces as the planner records them: in store order, tiling one iteration.
const ASCENDING: &[&[(u16, u8)]] = &[
    &[(0, 1)],
    &[(0, 2)],
    &[(0, 4)],
    &[
        (0, 4),
        (4, 4),
        (8, 4),
        (12, 4),
        (16, 4),
        (20, 4),
        (24, 4),
        (28, 4),
    ],
    &[(0, 1), (1, 2), (3, 1), (4, 4)],
    &[(0, 4), (4, 2)],
];
const DESCENDING: &[&[(u16, u8)]] = &[
    &[(0, 1)],
    &[(0, 2)],
    &[(0, 4)],
    &[(4, 4), (0, 4)],
    &[(7, 1), (5, 2), (4, 1), (0, 4)],
    &[(2, 4), (0, 2)],
];

/// The span from `start` to near `end`, made whole iterations.
fn whole(start: u32, end: u32, pieces: &[(u16, u8)]) -> (u32, u32) {
    let period: u32 = pieces.iter().map(|&(_, width)| u32::from(width)).sum();
    let end = start + ((end - start) / period).max(1) * period;
    (start, end)
}

#[test]
fn fills_take_the_hooks_a_block_at_a_time_unless_a_store_crosses_blocks() {
    for base in [MEM1, MEM2] {
        for (descending, shapes) in [(false, ASCENDING), (true, DESCENDING)] {
            for pieces in shapes {
                let period: u32 = pieces.iter().map(|&(_, width)| u32::from(width)).sum();
                for &(start, end) in SPANS {
                    // Each start the pieces' alignment can see.
                    for shift in 0..period.min(8) {
                        let span = whole(start + shift, end + shift, pieces);
                        let label =
                            format!("fill {base:#x} {span:x?} {pieces:?} descending {descending}");
                        let op = Op::Fill { pieces, descending };
                        // A store may start in the last bytes of a block, short of its width.
                        let crosses = pieces.iter().any(|&(offset, width)| {
                            let mut at = span.0 + u32::from(offset);
                            let mut crosses = false;
                            while at < span.1 {
                                crosses |= at % 32 > 32 - u32::from(width);
                                at += period;
                            }
                            crosses
                        });
                        let taken = check(base, Extra::None, span, op, &label);
                        // Stores aligned to their width never cross; others that happen
                        // not to may still be replayed store by store.
                        let aligned = pieces.iter().all(|&(offset, width)| {
                            (span.0 + u32::from(offset)).is_multiple_of(u32::from(width))
                                && period.is_multiple_of(u32::from(width))
                        });
                        if crosses {
                            assert!(!taken, "{label}: store by store");
                        } else if aligned {
                            assert!(taken, "{label}: a block at a time");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn nearby_copy_lines_require_individual_stores_but_provenance_can_batch() {
    for base in [MEM1, MEM2] {
        for &span in &SPANS[..3] {
            for descending in [false, true] {
                for extra in [Extra::CopyNearby, Extra::Provenance] {
                    let label = format!("{extra:?} {base:#x} {span:x?} descending {descending}");
                    let copy = Op::Copy { descending };
                    assert_eq!(
                        check(base, extra, span, copy, &label),
                        extra == Extra::Provenance,
                        "{label}"
                    );
                    let pieces = if descending {
                        DESCENDING[4]
                    } else {
                        ASCENDING[3]
                    };
                    let span = whole(span.0 & !7, span.1, pieces);
                    let fill = Op::Fill { pieces, descending };
                    assert_eq!(
                        check(base, extra, span, fill, &label),
                        extra == Extra::Provenance,
                        "{label}"
                    );
                }
            }
        }
    }
}

#[test]
fn spans_with_no_watched_block_change_nothing() {
    let base = MEM1;
    let mut m = machine(base, Extra::None, (0, 0));
    output(&mut m).ram.bulk = true;
    let before = state(&mut m);
    m.copy_loop_store(base + 0x8000, base + AREA + 0x400, 0x1000, false);
    m.fill_loop_store(base + AREA + 0x400, 0x1000, &[1, 2, 3, 4], &[(0, 4)], true);
    assert_eq!(state(&mut m), before);
}
