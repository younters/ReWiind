//! Spec 05b §2.2 fixtures: project-assembled fill loops run as translated code runs them,
//! with and without the host fill, must leave the same machine.
use super::copy_loop_tests::{
    CANARY, CODE, Compiled, DESTINATION, End, PLENTY, addi, addic_record, bc, bdnz, cmplw, d,
    fingerprint, gate_passes, machine, stb, stbu,
};
use super::*;
use crate::Profile;
use std::collections::HashSet;

fn sth(rs: u32, imm: i16, ra: u32) -> u32 {
    d(44, rs, ra, imm)
}
fn sthu(rs: u32, imm: i16, ra: u32) -> u32 {
    d(45, rs, ra, imm)
}
fn stw(rs: u32, imm: i16, ra: u32) -> u32 {
    d(36, rs, ra, imm)
}
fn stwu(rs: u32, imm: i16, ra: u32) -> u32 {
    d(37, rs, ra, imm)
}
fn lhz(rt: u32, imm: i16, ra: u32) -> u32 {
    d(40, rt, ra, imm)
}
fn rlwinm(ra: u32, rs: u32, sh: u32, mb: u32, me: u32, record: bool) -> u32 {
    (21 << 26) | (rs << 21) | (ra << 16) | (sh << 11) | (mb << 6) | (me << 1) | u32::from(record)
}
fn rlwimi(ra: u32, rs: u32, sh: u32, mb: u32, me: u32) -> u32 {
    (20 << 26) | (rs << 21) | (ra << 16) | (sh << 11) | (mb << 6) | (me << 1)
}
fn cmplwi(ra: u32, imm: u16) -> u32 {
    (10 << 26) | (ra << 16) | u32::from(imm)
}
fn cmpwi(ra: u32, imm: i16) -> u32 {
    (11 << 26) | (ra << 16) | u32::from(imm as u16)
}
fn neg(rt: u32, ra: u32) -> u32 {
    (31 << 26) | (rt << 21) | (ra << 16) | (104 << 1)
}
/// `rt = rb - ra`.
fn subf(rt: u32, ra: u32, rb: u32) -> u32 {
    (31 << 26) | (rt << 21) | (ra << 16) | (rb << 11) | (40 << 1)
}
fn mtctr(rs: u32) -> u32 {
    (31 << 26) | (rs << 21) | (9 << 16) | (467 << 1)
}
fn blt(words: i32) -> u32 {
    bc(12, 0, words)
}
fn beq(words: i32) -> u32 {
    bc(12, 2, words)
}
fn bne(words: i32) -> u32 {
    bc(4, 2, words)
}

#[cfg(feature = "play-layout")]
const DEADLINE: u64 = 1 << 40;

/// The physical address of a cached or uncached MEM1 or MEM2 address.
fn physical(effective: u32) -> u32 {
    effective & 0x1fff_ffff
}
/// A word that is no byte repeated.
const WORD: u32 = 0x1234_5678;

/// A fill loop as assembled at `CODE`, entered at `entry` with `setup` giving the registers
/// for `n` bytes from `destination` (its lowest address) of `value`.
struct Shape {
    name: &'static str,
    words: Vec<u32>,
    head: usize,
    latch: usize,
    entry: usize,
    /// Bytes per iteration.
    unroll: u32,
    setup: fn(&mut Cpu, u32, u32, u32),
}

impl Shape {
    fn at(&self, index: usize) -> u32 {
        CODE + 4 * index as u32
    }
}

fn shapes() -> Vec<Shape> {
    vec![
        Shape {
            name: "bytes counted by CTR",
            words: vec![stbu(4, 1, 3), bdnz(-1)],
            head: 0,
            latch: 1,
            entry: 0,
            unroll: 1,
            setup: |cpu, n, dst, value| {
                cpu.gpr[3] = dst - 1;
                cpu.gpr[4] = value;
                cpu.ctr = n;
            },
        },
        Shape {
            // Entered at the decrement, as a loop rotated by the compiler is.
            name: "halfwords by a recording decrement entered at the test",
            words: vec![sthu(4, 2, 6), addic_record(5, 5, -1), bne(-2)],
            head: 0,
            latch: 2,
            entry: 1,
            unroll: 2,
            setup: |cpu, n, dst, value| {
                cpu.gpr[6] = dst - 2;
                cpu.gpr[4] = value;
                cpu.gpr[5] = n / 2 + 1;
            },
        },
        Shape {
            name: "words bounded by a pointer compare",
            words: vec![stw(9, 0, 3), addi(3, 3, 4), cmplw(3, 5), blt(-3)],
            head: 0,
            latch: 3,
            entry: 0,
            unroll: 4,
            setup: |cpu, n, dst, value| {
                cpu.gpr[3] = dst;
                cpu.gpr[9] = value;
                cpu.gpr[5] = dst + n;
            },
        },
        Shape {
            name: "a 32-byte block of words counted by a recording decrement",
            words: vec![
                stw(7, 4, 3),
                addic_record(0, 0, -1),
                stw(7, 8, 3),
                stw(7, 12, 3),
                stw(7, 16, 3),
                stw(7, 20, 3),
                stw(7, 24, 3),
                stw(7, 28, 3),
                stwu(7, 32, 3),
                bne(-9),
            ],
            head: 0,
            latch: 9,
            entry: 0,
            unroll: 32,
            setup: |cpu, n, dst, value| {
                cpu.gpr[3] = dst - 4;
                cpu.gpr[7] = value;
                cpu.gpr[0] = n / 32;
            },
        },
        Shape {
            name: "mixed widths",
            words: vec![
                stb(4, 0, 3),
                sth(4, 1, 3),
                stb(4, 3, 3),
                stw(4, 4, 3),
                addi(3, 3, 8),
                bdnz(-5),
            ],
            head: 0,
            latch: 5,
            entry: 0,
            unroll: 8,
            setup: |cpu, n, dst, value| {
                cpu.gpr[3] = dst;
                cpu.gpr[4] = value;
                cpu.ctr = n / 8;
            },
        },
        Shape {
            name: "words walking down",
            words: vec![stwu(4, -4, 3), bdnz(-1)],
            head: 0,
            latch: 1,
            entry: 0,
            unroll: 4,
            setup: |cpu, n, dst, value| {
                cpu.gpr[3] = dst + n;
                cpu.gpr[4] = value;
                cpu.ctr = n / 4;
            },
        },
        Shape {
            name: "mixed widths walking down",
            words: vec![sth(8, -2, 3), stb(8, -3, 3), stbu(8, -4, 3), bdnz(-3)],
            head: 0,
            latch: 3,
            entry: 0,
            unroll: 4,
            setup: |cpu, n, dst, value| {
                cpu.gpr[3] = dst + n;
                cpu.gpr[8] = value;
                cpu.ctr = n / 4;
            },
        },
    ]
}

/// The bytes one iteration of `shape` stores for `value`, from its lowest byte.
fn iteration_bytes(shape: &Shape, value: u32) -> Vec<u8> {
    let mut m = machine(Profile::GameCube, &shape.words);
    let dst = DESTINATION + 0x8000;
    let n = 2 * shape.unroll;
    canaries(&mut m, dst, n);
    (shape.setup)(&mut m.cpu, n, dst, value);
    run(&mut m, &shape.words, shape.entry, PLENTY, false, &mut stop);
    let bytes = m.ram_backing(physical(dst), n as usize).unwrap();
    assert_eq!(bytes[..n as usize / 2], bytes[n as usize / 2..]);
    bytes[..shape.unroll as usize].to_vec()
}

/// Canaries around the `n` bytes from `dst`.
fn canaries(m: &mut Machine, dst: u32, n: u32) {
    m.write_physical(physical(dst) - 64, &vec![CANARY; n as usize + 128])
        .unwrap();
}

fn window(m: &Machine, dst: u32, n: u32) -> Vec<u8> {
    m.ram_backing(physical(dst) - 64, n as usize + 128)
        .unwrap()
        .to_vec()
}

type Service<'a> = &'a mut dyn FnMut(&mut Machine, i32, u32, u32) -> Option<i32>;

fn stop(_: &mut Machine, _: i32, _: u32, _: u32) -> Option<i32> {
    None
}

/// Run `words` from `entry` as a Play v2 direct function does: guest instructions charge the
/// countdown, and a taken backward branch with the countdown spent is a service point, where
/// `service` (given the branch and its target) gives a fresh countdown or ends the run. With
/// `hook`, each loop the emitter recognises asks the runtime where translated code asks: at
/// a taken backward branch after entering, after leaving the loop and after a service, when
/// the emitter's gate passes. The run ends when control leaves the words.
fn run(
    m: &mut Machine,
    words: &[u32],
    entry: usize,
    mut cd: i32,
    hook: bool,
    service: Service,
) -> (i32, End) {
    let cost = m.config.cycles_per_instruction as i32;
    let end = CODE + 4 * words.len() as u32;
    let word = |at: u32| words.get((at.checked_sub(CODE)? / 4) as usize).copied();
    m.cpu.pc = CODE + 4 * entry as u32;
    let mut disarmed = HashSet::new();
    loop {
        let pc = m.cpu.pc;
        if !(CODE..end).contains(&pc) {
            return (cd, End::Exit);
        }
        let op = ppc::lower(word(pc).unwrap());
        ppc::evaluate(&mut Compiled(m), &op).unwrap();
        cd -= cost;
        let target = m.cpu.pc;
        if !matches!(op, Op::Branch(_)) {
            continue;
        }
        if target == pc + 4 {
            // Leaving a loop arms it for the next entry.
            disarmed.remove(&pc);
            continue;
        }
        if target > pc {
            continue;
        }
        if cd <= 0 {
            match service(m, cd, pc, target) {
                Some(fresh) => {
                    cd = fresh;
                    disarmed.remove(&pc);
                }
                None => return (cd, End::Service),
            }
        }
        let Some(site) = mem_loop(target, pc, word) else {
            continue;
        };
        if hook && disarmed.insert(pc) && site.gate.is_none_or(|gate| gate_passes(gate, &m.cpu)) {
            let left = m.play_copy_loop(cd, target, pc);
            if left > 0 {
                cd = left;
                if m.cpu.pc != target {
                    disarmed.remove(&pc);
                }
            }
        }
    }
}

fn maybe_row(m: &Machine, head: u32) -> Option<&EntryReport> {
    m.library.as_ref().unwrap().loops.row(head)
}

fn row<'a>(m: &'a Machine, shape: &Shape) -> &'a EntryReport {
    maybe_row(m, shape.at(shape.head)).expect("the loop was entered")
}

fn native(m: &Machine, shape: &Shape) -> u64 {
    maybe_row(m, shape.at(shape.head)).map_or(0, |row| row.native.calls)
}

fn fallbacks(m: &Machine, shape: &Shape, reason: &str) -> u64 {
    maybe_row(m, shape.at(shape.head))
        .and_then(|row| row.fallbacks.get(reason).copied())
        .unwrap_or(0)
}

/// Fill with `shape` on a machine with the class and one with plain guest code, and check
/// they end alike.
#[allow(clippy::too_many_arguments)]
fn compare(
    guest: &mut Machine,
    host: &mut Machine,
    shape: &Shape,
    n: u32,
    dst: u32,
    value: u32,
    cd: i32,
    label: &str,
) -> (i32, End) {
    compare_after(guest, host, shape, n, dst, value, cd, label, &mut |_| {})
}

/// `compare`, with `prepare` run on each machine just before the loop.
#[allow(clippy::too_many_arguments)]
fn compare_after(
    guest: &mut Machine,
    host: &mut Machine,
    shape: &Shape,
    n: u32,
    dst: u32,
    value: u32,
    cd: i32,
    label: &str,
    prepare: &mut dyn FnMut(&mut Machine),
) -> (i32, End) {
    for m in [&mut *guest, &mut *host] {
        canaries(m, dst, n);
        (shape.setup)(&mut m.cpu, n, dst, value);
        prepare(m);
    }
    let want = run(guest, &shape.words, shape.entry, cd, false, &mut stop);
    let got = run(host, &shape.words, shape.entry, cd, true, &mut stop);
    assert_eq!(got, want, "{label}: end and countdown");
    assert_eq!(host.cpu, guest.cpu, "{label}: registers");
    assert_eq!(window(host, dst, n), window(guest, dst, n), "{label}: RAM");
    assert_eq!(host.reservation, guest.reservation, "{label}: reservation");
    assert_eq!(host.time, guest.time, "{label}: time");
    want
}

#[test]
fn fill_loops_match_guest_execution_and_take_the_host_fill_once_qualified() {
    for shape in shapes() {
        let mut guest = machine(Profile::GameCube, &shape.words);
        let mut host = machine(Profile::GameCube, &shape.words);
        for value in [WORD, 0xabab_abab, 0] {
            for n in [0, 1, 2, 63, 64, 100, 512, 1000, 4099] {
                let n = n / shape.unroll * shape.unroll;
                if n == 0 && shape.entry == shape.head {
                    // These forms run the body at least once.
                    continue;
                }
                for offset in 0..4 {
                    let label = format!("{}: {n} bytes of {value:#x}, offset {offset}", shape.name);
                    let dst = DESTINATION + offset * 9;
                    let (_, end) =
                        compare(&mut guest, &mut host, &shape, n, dst, value, PLENTY, &label);
                    assert_eq!(end, End::Exit, "{label}");
                }
            }
        }
        let row = row(&host, &shape);
        assert_eq!(row.class, "fill_loop", "{}", shape.name);
        assert!(row.native.calls > 0, "{}: no host fill", shape.name);
        assert_eq!(row.initial_shadow.calls, 3, "{}", shape.name);
        assert_eq!(row.shadow_mismatches, 0, "{}", shape.name);
        assert_eq!(row.native.splits, 0, "{}", shape.name);
        assert_eq!(
            row.native.iterations * u64::from(shape.unroll),
            row.native.bytes,
            "{}",
            shape.name
        );
        // Translated code asks about short entries only when it has no gate for them.
        let gated = mem_loop(shape.at(shape.head), shape.at(shape.latch), |at| {
            shape.words.get(((at - CODE) / 4) as usize).copied()
        })
        .unwrap()
        .gate
        .is_some();
        assert_eq!(
            fallbacks(&host, &shape, Reason::TooLittleWork.name()) > 0,
            !gated,
            "{}",
            shape.name
        );
    }
}

#[test]
fn the_host_writes_the_big_endian_pattern_from_the_loops_own_phase() {
    let all = shapes();
    // The bytes of one iteration, from its lowest byte, as the guest stores them.
    for (shape, bytes) in [
        (&all[0], vec![0x78]),
        (&all[1], vec![0x56, 0x78]),
        (&all[2], vec![0x12, 0x34, 0x56, 0x78]),
        (
            &all[4],
            vec![0x78, 0x56, 0x78, 0x78, 0x12, 0x34, 0x56, 0x78],
        ),
        (&all[5], vec![0x12, 0x34, 0x56, 0x78]),
        (&all[6], vec![0x78, 0x78, 0x56, 0x78]),
    ] {
        assert_eq!(iteration_bytes(shape, WORD), bytes, "{}", shape.name);
        let mut host = machine(Profile::GameCube, &shape.words);
        for call in 0..5 {
            let (n, dst) = (2000 / shape.unroll * shape.unroll, DESTINATION + 3 + call);
            canaries(&mut host, dst, n);
            (shape.setup)(&mut host.cpu, n, dst, WORD);
            run(
                &mut host,
                &shape.words,
                shape.entry,
                PLENTY,
                true,
                &mut stop,
            );
            let filled = host.ram_backing(physical(dst), n as usize).unwrap();
            assert!(
                filled
                    .chunks(bytes.len())
                    .all(|chunk| chunk == bytes.as_slice()),
                "{}: call {call}",
                shape.name
            );
        }
        // Three shadows qualify the domain.
        assert_eq!(native(&host, shape), 2, "{}", shape.name);
    }
}

#[test]
fn fills_end_where_the_countdown_runs_out_and_guest_code_meets_the_service_point() {
    let shape = &shapes()[3];
    let mut guest = machine(Profile::GameCube, &shape.words);
    let mut host = machine(Profile::GameCube, &shape.words);
    // Ten instructions an iteration: 999 cycles leave room for 99 before the service point.
    for (call, cd) in [999, 1000, 1001, 1009, 1010, 1011, 15]
        .into_iter()
        .enumerate()
    {
        let label = format!("countdown {cd}");
        let dst = DESTINATION + 4 * call as u32;
        let (left, end) = compare(&mut guest, &mut host, shape, 64_000, dst, WORD, cd, &label);
        assert_eq!(end, End::Service, "{label}");
        assert!(left <= 0, "{label}");
    }
    let row = row(&host, shape);
    assert!(row.native.splits > 0);
    assert_eq!(row.native.splits, row.native.calls);
    assert!(
        fallbacks(&host, shape, Reason::Observation.name()) > 0,
        "a countdown of 15 fills nothing"
    );
}

/// A memset as a compiler might write it, from `r3` for `r5` bytes of the low byte of `r4`:
/// byte stores up to a word boundary, a counted loop of 32-byte blocks of words, then byte
/// stores for the rest.
fn routine() -> (Vec<u32>, [(usize, usize); 3]) {
    let words = vec![
        rlwinm(4, 4, 0, 24, 31, false), // 0
        rlwimi(4, 4, 8, 16, 23),
        rlwimi(4, 4, 16, 0, 15),
        cmplwi(5, 8),
        blt(23), // 4: to the tail at 27
        neg(0, 3),
        rlwinm(0, 0, 0, 30, 31, true),
        beq(6), // 7: to the blocks at 13
        subf(5, 0, 5),
        mtctr(0),
        stb(4, 0, 3), // 10: leading bytes
        addi(3, 3, 1),
        bdnz(-2),
        rlwinm(0, 5, 27, 5, 31, true), // 13: blocks
        beq(12),                       // to the rest at 26
        mtctr(0),
        stw(4, 0, 3), // 16: a block
        stw(4, 4, 3),
        stw(4, 8, 3),
        stw(4, 12, 3),
        stw(4, 16, 3),
        stw(4, 20, 3),
        stw(4, 24, 3),
        stw(4, 28, 3),
        addi(3, 3, 32),
        bdnz(-9),                       // 25
        rlwinm(5, 5, 0, 27, 31, false), // 26: the rest
        cmpwi(5, 0),                    // 27: the tail
        beq(5),                         // to the end at 33
        mtctr(5),
        stb(4, 0, 3), // 30: trailing bytes
        addi(3, 3, 1),
        bdnz(-2),
    ];
    (words, [(10, 12), (16, 25), (30, 32)])
}

#[test]
fn only_the_counted_loop_runs_on_the_host_and_misaligned_ends_stay_guest_code() {
    let (words, [lead, block, tail]) = routine();
    let at = |index: usize| CODE + 4 * index as u32;
    for profile in [Profile::GameCube, Profile::Wii] {
        let mut guest = machine(profile, &words);
        let mut host = machine(profile, &words);
        let base = if profile == Profile::Wii {
            0x9020_0000
        } else {
            DESTINATION
        };
        for n in [0, 1, 7, 8, 31, 33, 100, 415, 448, 500, 1000, 4097] {
            for offset in 0..4 {
                let label = format!("{profile:?}: {n} bytes at offset {offset}");
                let dst = base + 0x40 * offset + offset;
                let mut ends = Vec::new();
                for (m, hook) in [(&mut guest, false), (&mut host, true)] {
                    canaries(m, dst, n);
                    m.cpu.gpr[3] = dst;
                    m.cpu.gpr[4] = 0x5a5a_5a00 | (n + offset) & 0xff;
                    m.cpu.gpr[5] = n;
                    ends.push(run(m, &words, 0, PLENTY, hook, &mut stop));
                }
                assert_eq!(ends[0], ends[1], "{label}");
                assert_eq!(host.cpu, guest.cpu, "{label}: registers");
                assert_eq!(
                    window(&host, dst, n),
                    window(&guest, dst, n),
                    "{label}: RAM"
                );
                let filled = host.ram_backing(physical(dst), n as usize).unwrap();
                let byte = ((n + offset) & 0xff) as u8;
                assert!(filled.iter().all(|&b| b == byte), "{label}: the fill");
                assert_eq!(host.time, guest.time, "{label}: time");
            }
        }
        // The edges are too short to ask about; the blocks qualify and run on the host.
        assert!(maybe_row(&host, at(lead.0)).is_none());
        assert!(maybe_row(&host, at(tail.0)).is_none());
        let row = maybe_row(&host, at(block.0)).unwrap();
        assert!(row.native.calls > 0, "{profile:?}");
        assert_eq!(row.shadow_mismatches, 0);
    }
}

#[test]
fn output_watched_destinations_get_the_stamps_and_disarms_of_the_guest_stores() {
    struct Discard;
    impl crate::rendering::Sink for Discard {
        fn submit(&mut self, _: crate::rendering::Command) {}
    }
    let all = shapes();
    for shape in [&all[0], &all[2], &all[3], &all[4], &all[5], &all[6]] {
        for profile in [Profile::GameCube, Profile::Wii] {
            let mut guest = machine(profile, &shape.words);
            let mut host = machine(profile, &shape.words);
            let base = if profile == Profile::Wii {
                0x9020_0000
            } else {
                DESTINATION
            };
            for m in [&mut guest, &mut host] {
                m.set_render_sink(crate::RenderMode::Mirror, Discard);
                m.refresh_limits(u64::MAX);
            }
            for (call, (offset, n)) in [
                (5, 2000),
                (0, 1000),
                (33, 1001),
                (7, 4096),
                (100, 640),
                (30, 9000),
            ]
            .into_iter()
            .enumerate()
            {
                let dst = base + offset;
                let label = format!("{} {profile:?} call {call}", shape.name);
                for m in [&mut guest, &mut host] {
                    let output = m.render_output.as_mut().unwrap();
                    // Watched from just after the start to past the end, and observed.
                    output.ram.range(physical(dst) + 3, n as usize);
                    output.ram.range(physical(dst) + n + 40, 64);
                    // A watched block alone, far in.
                    output.ram.range(physical(dst) + n / 2 + 1, 2);
                    // Texture blocks, which runs stamp ahead, from a third in to past the end.
                    output.watch_texture_for_test(physical(dst) + n / 3, n as usize);
                }
                let n = n / shape.unroll * shape.unroll;
                compare(&mut guest, &mut host, shape, n, dst, WORD, PLENTY, &label);
                assert_eq!(
                    fingerprint(&host),
                    fingerprint(&guest),
                    "{label}: watch state"
                );
            }
            assert!(native(&host, shape) > 0, "{} {profile:?}", shape.name);
        }
    }
}

#[test]
fn fills_resolve_pending_copies_they_cover_partly_and_drop_those_they_cover_entirely() {
    struct Discard;
    impl crate::rendering::Sink for Discard {
        fn submit(&mut self, _: crate::rendering::Command) {}
    }
    let shape = &shapes()[3];
    let mut guest = machine(Profile::GameCube, &shape.words);
    let mut host = machine(Profile::GameCube, &shape.words);
    for m in [&mut guest, &mut host] {
        m.set_render_sink(crate::RenderMode::Mirror, Discard);
        m.refresh_limits(u64::MAX);
    }
    let n = 4096;
    for call in 0..4 {
        let dst = DESTINATION + 32 * call;
        compare(
            &mut guest, &mut host, shape, n, dst, WORD, PLENTY, "qualify",
        );
    }
    let pending = |m: &Machine| m.render_output.as_ref().unwrap().has_pending_copies();
    let overlaps = |m: &Machine, at: u32, size: usize| {
        m.render_output
            .as_ref()
            .unwrap()
            .copy_span_may_overlap(at, size)
    };
    for (label, offset, bytes, dropped) in [
        ("entirely covered", 1024, 256, true),
        ("covered at its start", n - 64, 256, false),
        ("covered at its end", 64, 256, false),
    ] {
        let dst = DESTINATION;
        // The guest's first iteration starts the span, so the host fill starts 32 bytes in.
        let copy = physical(dst) + offset - if offset == 64 { 128 } else { 0 };
        let before = native(&host, shape);
        compare_after(
            &mut guest,
            &mut host,
            shape,
            n,
            dst,
            WORD,
            PLENTY,
            label,
            &mut |m| {
                m.render_output
                    .as_mut()
                    .unwrap()
                    .add_pending_copy_for_test(copy, bytes)
            },
        );
        assert_eq!(native(&host, shape), before + 1, "{label}: the host fill");
        assert_eq!(pending(&host), !dropped, "{label}: the copy stays pending");
        if !dropped {
            // The bytes the fill left are the fill's, and the copy keeps the others.
            assert_eq!(
                overlaps(&host, copy, bytes),
                overlaps(&guest, copy, bytes),
                "{label}"
            );
        }
        for m in [&mut guest, &mut host] {
            m.render_output
                .as_mut()
                .unwrap()
                .clear_pending_copies_for_test();
        }
    }
    assert_eq!(fallbacks(&host, shape, Reason::PendingCopy.name()), 0);
}

#[test]
fn recognition_covers_widths_unrolling_and_invariant_registers_only() {
    let shape = |words: &[u32]| {
        let base = 0x10_0000;
        mem_loop(base, base + 4 * (words.len() as u32 - 1), |at| {
            words.get(((at - base) / 4) as usize).copied()
        })
    };
    // The emitter's gates: CTR, the recording decrement to zero, none for a pointer bound.
    // The minimum is 64 bytes or 192 instructions, whichever is more iterations.
    let gates: Vec<_> = shapes()
        .iter()
        .map(|s| {
            let found = shape(&s.words).unwrap();
            assert!(found.fill, "{}", s.name);
            found.gate
        })
        .collect();
    assert_eq!(
        gates,
        [
            Some(MemLoopGate::Ctr { minimum: 96 }),
            Some(MemLoopGate::Difference {
                a: (Some(5), -1),
                b: (None, 0),
                negate: false,
                below: 63,
            }),
            None,
            Some(MemLoopGate::Difference {
                a: (Some(0), -1),
                b: (None, 0),
                negate: false,
                below: 19,
            }),
            Some(MemLoopGate::Ctr { minimum: 32 }),
            Some(MemLoopGate::Ctr { minimum: 96 }),
            Some(MemLoopGate::Ctr { minimum: 48 }),
        ]
    );
    let (words, loops) = routine();
    let found: Vec<_> = loops
        .iter()
        .map(|&(head, latch)| shape(&words[head..=latch]).is_some_and(|found| found.fill))
        .collect();
    assert_eq!(found, [true, true, true]);
    for (words, label) in [
        (vec![lhz(0, 0, 4), sthu(0, 2, 3), bdnz(-2)], "a load"),
        (
            vec![stw(4, 0, 3), stw(5, 4, 3), addi(3, 3, 8), bdnz(-3)],
            "two registers",
        ),
        (
            vec![stw(4, 0, 3), stw(4, 8, 3), addi(3, 3, 8), bdnz(-3)],
            "a gap",
        ),
        (
            vec![stw(4, 4, 3), stw(4, 0, 3), addi(3, 3, 8), bdnz(-3)],
            "stores out of order",
        ),
        (vec![stwu(3, 4, 3), bdnz(-1)], "the pointer stored"),
        (
            vec![stw(4, 0, 3), addi(4, 4, 1), addi(3, 3, 4), bdnz(-3)],
            "a changing value",
        ),
        (vec![stbu(4, 1, 3), 0x4800_0001, bdnz(-2)], "a call"),
        (vec![stbu(4, 2, 3), bdnz(-1)], "stride and width differ"),
    ] {
        assert!(shape(&words).is_none(), "{label}");
    }
}

#[test]
fn the_emitters_gate_skips_only_entries_the_runtime_rejects_as_below_break_even() {
    let all = shapes();
    // The register holding the count, for the forms with a gate.
    for (shape, count) in [
        (&all[0], None),
        (&all[1], Some(5)),
        (&all[3], Some(0)),
        (&all[4], None),
    ] {
        let (head, latch) = (shape.at(shape.head), shape.at(shape.latch));
        let gate = mem_loop(head, latch, |at| {
            shape.words.get(((at - CODE) / 4) as usize).copied()
        })
        .unwrap()
        .gate
        .unwrap();
        let mut m = machine(Profile::GameCube, &shape.words);
        let body = (shape.latch - shape.head + 1) as u32;
        let minimum = MEM_LOOP_MIN_BYTES
            .div_ceil(shape.unroll)
            .max(MEM_LOOP_MIN_INSTRUCTIONS.div_ceil(body));
        for value in [
            0,
            1,
            2,
            minimum - 1,
            minimum,
            minimum + 1,
            1000,
            0x7fff_ffff,
            0x8000_0000,
            u32::MAX,
        ] {
            (shape.setup)(&mut m.cpu, 64, DESTINATION, WORD);
            match count {
                Some(reg) => m.cpu.gpr[reg] = value,
                None => m.cpu.ctr = value,
            }
            m.cpu.pc = head;
            let passes = gate_passes(gate, &m.cpu);
            let rejected = |m: &Machine| {
                fallbacks(m, shape, Reason::TooLittleWork.name())
                    + fallbacks(m, shape, Reason::Inputs.name())
            };
            let before = rejected(&m);
            let left = m.play_copy_loop(PLENTY, head, latch);
            let label = format!("{}: count {value:#x}", shape.name);
            if !passes {
                assert_eq!(
                    (left, rejected(&m)),
                    (0, before + 1),
                    "{label}: skipped but filled"
                );
            }
            if (minimum..=1000).contains(&value) {
                assert!(passes, "{label}: enough iterations, but skipped");
            }
        }
    }
}

/// The host cost of an entry, not a fixture. Run it optimised, on its own:
/// `cargo test --release -p alchemii-runtime --lib fill_loop_entry_cost -- --ignored --nocapture`.
/// It prints 2.4 GHz cycles per qualified entry and per byte, with the output mirror attached
/// and nothing watched, as a game runs, next to the cycles the translated guest loop spends
/// at 3.5 cycles a guest instruction.
#[test]
#[ignore]
fn fill_loop_entry_cost() {
    use std::time::Instant;
    struct Discard;
    impl crate::rendering::Sink for Discard {
        fn submit(&mut self, _: crate::rendering::Command) {}
    }
    const HZ: f64 = 2.4e9;
    let all = shapes();
    for shape in [&all[0], &all[3], &all[4]] {
        let (head, latch) = (shape.at(shape.head), shape.at(shape.latch));
        let body = f64::from((shape.latch - shape.head + 1) as u32);
        for n in [64, 256, 416, 512, 1024, 4096] {
            let n = n / shape.unroll * shape.unroll;
            let mut m = machine(Profile::GameCube, &shape.words);
            m.set_render_sink(crate::RenderMode::Mirror, Discard);
            m.refresh_limits(u64::MAX);
            let call = |m: &mut Machine, index: u32| {
                (shape.setup)(&mut m.cpu, n, DESTINATION + 8 * (index & 7), WORD);
                m.cpu.pc = head;
                std::hint::black_box(m.play_copy_loop(PLENTY, head, latch))
            };
            for index in 0..16 {
                call(&mut m, index);
            }
            let calls = (4_000_000 / (n + 64)).max(2000);
            let start = Instant::now();
            for index in 0..calls {
                call(&mut m, index);
            }
            let cycles = start.elapsed().as_secs_f64() * HZ / f64::from(calls);
            let guest = 3.5 * body * f64::from(n / shape.unroll);
            println!(
                "{:<60} {n:>5} B: {cycles:8.0} cycles/call {:6.2} cycles/B  guest about {guest:8.0}  native {}",
                shape.name,
                cycles / f64::from(n),
                row(&m, shape).native.calls,
            );
        }
    }
}

#[cfg(feature = "play-layout")]
mod events {
    use super::*;
    use crate::region_abi::{pprt_play_enter_slice, pprt_play_service, pprt_refresh_limits};

    fn service(m: &mut Machine, cd: i32, latch: u32, head: u32) -> Option<i32> {
        let fresh = pprt_play_service(m, cd, DEADLINE, latch, head);
        (fresh > 0).then_some(fresh)
    }

    /// Qualify the split domain on both machines alike.
    fn qualify(guest: &mut Machine, host: &mut Machine, shape: &Shape) {
        for call in 0..4 {
            let dst = DESTINATION + call;
            compare(guest, host, shape, 3000, dst, WORD, 1000, "qualify splits");
        }
        assert!(row(host, shape).native.splits > 0);
    }

    /// Fill `n` bytes in a slice on both machines, servicing events as Play v2 does, and
    /// check they end alike, with `end`.
    fn run_sliced(
        guest: &mut Machine,
        host: &mut Machine,
        shape: &Shape,
        n: u32,
        end: End,
        label: &str,
    ) {
        for m in [&mut *guest, &mut *host] {
            canaries(m, DESTINATION, n);
            (shape.setup)(&mut m.cpu, n, DESTINATION, WORD);
        }
        let mut ends = Vec::new();
        for (m, hook) in [(&mut *guest, false), (&mut *host, true)] {
            pprt_refresh_limits(m, DEADLINE);
            let cd = pprt_play_enter_slice(m, DEADLINE);
            assert!(cd > 0, "{label}: slice");
            ends.push(run(m, &shape.words, shape.entry, cd, hook, &mut service));
        }
        assert_eq!(ends[0], ends[1], "{label}: end and countdown");
        assert_eq!(ends[0].1, end, "{label}: how the run ends");
        assert_eq!(host.cpu, guest.cpu, "{label}: registers");
        assert_eq!(host.time, guest.time, "{label}: time");
        assert_eq!(
            window(host, DESTINATION, n),
            window(guest, DESTINATION, n),
            "{label}: RAM"
        );
        if host.hardware.is_some() {
            assert!(
                host.save_state().unwrap() == guest.save_state().unwrap(),
                "{label}: machine state"
            );
        }
    }

    #[test]
    fn a_decrementer_interrupt_inside_the_loop_is_taken_at_the_same_iteration() {
        let shape = &shapes()[0];
        let mut guest = machine(Profile::GameCube, &shape.words);
        let mut host = machine(Profile::GameCube, &shape.words);
        qualify(&mut guest, &mut host, shape);
        let splits = row(&host, shape).native.splits;
        for m in [&mut guest, &mut host] {
            m.cpu.msr |= ppc::MSR_EE;
            // About 2,000 cycles from now at three cycles a bus tick and four a decrement.
            State::write_spr(m, 22, 160).unwrap();
        }
        // The interrupt unwinds to the dispatcher at the service point.
        run_sliced(
            &mut guest,
            &mut host,
            shape,
            20_000,
            End::Service,
            "decrementer",
        );
        assert_eq!(host.cpu.pc, 0x900, "the decrementer interrupt was taken");
        assert_eq!(host.cpu.spr[26], CODE, "it interrupts at the loop head");
        let filled = 20_000 - host.cpu.ctr;
        assert!(filled > 100 && filled < 19_000, "mid-loop: {filled} bytes");
        assert!(
            row(&host, shape).native.splits > splits,
            "the host fill split"
        );
    }

    #[test]
    fn a_dma_completing_inside_the_loop_lands_between_the_same_iterations() {
        struct Silent;
        impl crate::Host for Silent {}
        let shape = &shapes()[0];
        let n = 40_000;
        // 40,000 bytes at two instructions a byte take about 80,000 cycles. 4 KiB from
        // auxiliary RAM at 2.5 MB/s lands after about 25,000, with the fill near 12,500
        // bytes: behind it the zeros stay, ahead of it the fill overwrites them.
        for (ahead, survives) in [(2048, true), (28_672, false)] {
            let mut guest = machine(Profile::GameCube, &shape.words);
            let mut host = machine(Profile::GameCube, &shape.words);
            for m in [&mut guest, &mut host] {
                m.attach_gamecube(crate::HardwareConfig::default(), Vec::new(), None, Silent);
                m.refresh_limits(u64::MAX);
            }
            qualify(&mut guest, &mut host, shape);
            let splits = row(&host, shape).native.splits;
            let target = physical(DESTINATION) + ahead;
            for m in [&mut guest, &mut host] {
                for (offset, value) in [
                    (0x20, target >> 16),
                    (0x22, target & 0xffff),
                    (0x24, 0),
                    (0x26, 0),
                    (0x28, 0x8000),
                    (0x2a, 4096),
                ] {
                    m.compiled_store::<2>(0xcc00_5000 + offset, u64::from(value))
                        .unwrap();
                }
            }
            let label = format!("DMA {ahead} bytes in");
            // The completion is serviced inside the loop, which then runs to its end.
            run_sliced(&mut guest, &mut host, shape, n, End::Exit, &label);
            let filled = host.ram_backing(physical(DESTINATION), n as usize).unwrap();
            let landed = ahead as usize..ahead as usize + 4096;
            let zeros = filled[landed.clone()].iter().all(|&byte| byte == 0);
            assert_eq!(zeros, survives, "{label}: the DMA's bytes");
            assert!(
                filled[..landed.start]
                    .iter()
                    .chain(&filled[landed.end..])
                    .all(|&byte| byte == 0x78),
                "{label}: the rest filled"
            );
            assert!(
                row(&host, shape).native.splits > splits,
                "{label}: the host fill split"
            );
        }
    }
}
