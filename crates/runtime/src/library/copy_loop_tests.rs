//! Spec 05b §2.1 fixtures: project-assembled byte-copy loops run as translated code runs
//! them, with and without the host copy, must leave the same machine.
use super::*;
use crate::{Config, NullBus, Profile};
use ppc::{MSR_DR, MSR_IR};

pub(super) const CODE: u32 = 0x8000_3000;
pub(super) const SOURCE: u32 = 0x8010_0000;
pub(super) const DESTINATION: u32 = 0x8020_0000;
pub(super) const CANARY: u8 = 0xee;
/// A countdown no loop here spends.
pub(super) const PLENTY: i32 = 1 << 24;

pub(super) fn d(op: u32, rt: u32, ra: u32, imm: i16) -> u32 {
    (op << 26) | (rt << 21) | (ra << 16) | u32::from(imm as u16)
}

pub(super) fn lbz(rt: u32, imm: i16, ra: u32) -> u32 {
    d(34, rt, ra, imm)
}
fn lbzu(rt: u32, imm: i16, ra: u32) -> u32 {
    d(35, rt, ra, imm)
}
pub(super) fn stb(rs: u32, imm: i16, ra: u32) -> u32 {
    d(38, rs, ra, imm)
}
pub(super) fn stbu(rs: u32, imm: i16, ra: u32) -> u32 {
    d(39, rs, ra, imm)
}
pub(super) fn addi(rt: u32, ra: u32, imm: i16) -> u32 {
    d(14, rt, ra, imm)
}
pub(super) fn addic_record(rt: u32, ra: u32, imm: i16) -> u32 {
    d(13, rt, ra, imm)
}
pub(super) fn cmplw(ra: u32, rb: u32) -> u32 {
    (31 << 26) | (ra << 16) | (rb << 11) | (32 << 1)
}
pub(super) fn bc(bo: u32, bi: u32, words: i32) -> u32 {
    (16 << 26) | (bo << 21) | (bi << 16) | ((words * 4) as u32 & 0xfffc)
}
pub(super) fn bdnz(words: i32) -> u32 {
    bc(16, 0, words)
}

/// A loop as assembled at `CODE`, entered at `entry` with `setup` giving the registers for
/// `n` bytes from `source` to `destination` (lowest addresses).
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
            name: "update forms counted by CTR",
            words: vec![lbzu(0, 1, 4), stbu(0, 1, 3), bdnz(-2)],
            head: 0,
            latch: 2,
            entry: 0,
            unroll: 1,
            setup: |cpu, n, dst, src| {
                cpu.gpr[4] = src - 1;
                cpu.gpr[3] = dst - 1;
                cpu.ctr = n;
            },
        },
        Shape {
            // Entered at the decrement, as a loop rotated by the compiler is.
            name: "recording decrement entered at the test",
            words: vec![
                lbzu(0, 1, 4),
                stbu(0, 1, 6),
                addic_record(5, 5, -1),
                bc(4, 2, -3),
            ],
            head: 0,
            latch: 3,
            entry: 2,
            unroll: 1,
            setup: |cpu, n, dst, src| {
                cpu.gpr[4] = src - 1;
                cpu.gpr[6] = dst - 1;
                cpu.gpr[5] = n + 1;
            },
        },
        Shape {
            name: "separate updates bounded by a pointer compare",
            words: vec![
                lbz(0, 0, 4),
                addi(4, 4, 1),
                stb(0, 0, 3),
                addi(3, 3, 1),
                cmplw(3, 5),
                bc(12, 0, -5),
            ],
            head: 0,
            latch: 5,
            entry: 0,
            unroll: 1,
            setup: |cpu, n, dst, src| {
                cpu.gpr[4] = src;
                cpu.gpr[3] = dst;
                cpu.gpr[5] = dst + n;
            },
        },
        Shape {
            name: "unrolled twice",
            words: vec![
                lbz(7, 0, 4),
                lbz(8, 1, 4),
                stb(7, 0, 3),
                stb(8, 1, 3),
                addi(4, 4, 2),
                addi(3, 3, 2),
                bdnz(-6),
            ],
            head: 0,
            latch: 6,
            entry: 0,
            unroll: 2,
            setup: |cpu, n, dst, src| {
                cpu.gpr[4] = src;
                cpu.gpr[3] = dst;
                cpu.ctr = n / 2;
            },
        },
        Shape {
            name: "walking down",
            words: vec![lbzu(0, -1, 4), stbu(0, -1, 3), bdnz(-2)],
            head: 0,
            latch: 2,
            entry: 0,
            unroll: 1,
            setup: |cpu, n, dst, src| {
                cpu.gpr[4] = src + n;
                cpu.gpr[3] = dst + n;
                cpu.ctr = n;
            },
        },
        Shape {
            name: "other registers",
            words: vec![lbzu(11, 1, 9), stbu(11, 1, 10), bdnz(-2)],
            head: 0,
            latch: 2,
            entry: 0,
            unroll: 1,
            setup: |cpu, n, dst, src| {
                cpu.gpr[9] = src - 1;
                cpu.gpr[10] = dst - 1;
                cpu.ctr = n;
            },
        },
    ]
}

pub(super) fn machine(profile: Profile, words: &[u32]) -> Machine {
    let mut m = Machine::new(Config::new(profile), NullBus);
    m.map_boot_memory();
    m.cpu.msr = MSR_DR | MSR_IR;
    m.refresh_limits(u64::MAX);
    m.set_library_shortcuts(true);
    m.cpu.gpr = std::array::from_fn(|i| 0x5a5a_0000 | (i as u32 * 0x111));
    m.cpu.cr = 0x6c3a_9be1;
    m.cpu.xer = ppc::XER_SO;
    m.cpu.lr = 0x8000_1234;
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
    m.write_physical(CODE & 0x0fff_ffff, &bytes).unwrap();
    for at in (CODE..CODE + 4 * words.len() as u32).step_by(4) {
        m.fetch(at).unwrap();
    }
    m
}

pub(super) fn physical(effective: u32) -> u32 {
    effective & 0x0fff_ffff
}

/// Fill the bytes around both buffers: a pattern at the source, canaries elsewhere.
fn fill(m: &mut Machine, src: u32, dst: u32, n: u32, seed: u8) {
    let pad = 64;
    let canaries = vec![CANARY; (n + 2 * pad) as usize];
    m.write_physical(physical(dst) - pad, &canaries).unwrap();
    let pattern: Vec<u8> = (0..n + 2 * pad)
        .map(|i| (i as u8).wrapping_mul(13).wrapping_add(seed) | 1)
        .collect();
    m.write_physical(physical(src) - pad, &pattern).unwrap();
}

/// The bytes a test compares around both buffers.
fn ram(m: &Machine, spans: &[(u32, u32)]) -> Vec<u8> {
    spans
        .iter()
        .flat_map(|&(at, n)| {
            m.ram_backing(physical(at) - 64, n as usize + 128)
                .unwrap()
                .to_vec()
        })
        .collect()
}

/// A `State` whose loads and stores take the paths translated code takes for RAM.
pub(super) struct Compiled<'a>(pub(super) &'a mut Machine);

impl State for Compiled<'_> {
    fn cpu(&mut self) -> &mut Cpu {
        &mut self.0.cpu
    }
    fn load(&mut self, access: Access) -> ppc::Result<u64> {
        match access.width {
            1 => self.0.compiled_load::<1>(access.address),
            2 => self.0.compiled_load::<2>(access.address),
            4 => self.0.compiled_load::<4>(access.address),
            _ => self.0.compiled_load::<8>(access.address),
        }
    }
    fn store(&mut self, store: Store) -> ppc::Result<()> {
        let Store { access, value } = store;
        match access.width {
            1 => self.0.compiled_store::<1>(access.address, value),
            2 => self.0.compiled_store::<2>(access.address, value),
            4 => self.0.compiled_store::<4>(access.address, value),
            _ => self.0.compiled_store::<8>(access.address, value),
        }
    }
    fn check(&mut self, access: Access, write: bool) -> ppc::Result<()> {
        State::check(self.0, access, write)
    }
    fn reserve(&mut self, address: u32) -> ppc::Result<()> {
        State::reserve(self.0, address)
    }
    fn conditional_store(&mut self, store: Store) -> ppc::Result<bool> {
        State::conditional_store(self.0, store)
    }
    fn invalidate(&mut self, address: u32) -> ppc::Result<()> {
        State::invalidate(self.0, address)
    }
    fn check_cache_store_translation(&self, at: u32) -> ppc::Result<()> {
        State::check_cache_store_translation(self.0, at)
    }
    fn check_cache_zero(&self, at: u32) -> ppc::Result<()> {
        State::check_cache_zero(self.0, at)
    }
    fn read_spr(&mut self, reg: u16) -> ppc::Result<u32> {
        State::read_spr(self.0, reg)
    }
    fn write_spr(&mut self, reg: u16, value: u32) -> ppc::Result<()> {
        State::write_spr(self.0, reg, value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    Exit,
    Service,
}

/// Run the loop of `shape` as a Play v2 direct function does: guest instructions charge the
/// countdown, and a taken backward branch with the countdown spent is a service point, where
/// `service` gives a fresh countdown or ends the run. With `hook`, the copy is tried where
/// the emitter tries it: at a taken backward branch after entering and after each service.
fn translated(
    m: &mut Machine,
    shape: &Shape,
    mut cd: i32,
    hook: bool,
    service: &mut dyn FnMut(&mut Machine, i32) -> Option<i32>,
) -> (i32, End) {
    let cost = m.config.cycles_per_instruction as i32;
    let (head, latch) = (shape.at(shape.head), shape.at(shape.latch));
    m.cpu.pc = shape.at(shape.entry);
    let mut armed = hook;
    loop {
        let pc = m.cpu.pc;
        if !(head..=latch).contains(&pc) {
            return (cd, End::Exit);
        }
        let word = shape.words[((pc - CODE) / 4) as usize];
        ppc::evaluate(&mut Compiled(m), &ppc::lower(word)).unwrap();
        cd -= cost;
        if pc != latch || m.cpu.pc != head {
            continue;
        }
        if cd <= 0 {
            match service(m, cd) {
                Some(fresh) => {
                    cd = fresh;
                    armed = hook;
                }
                None => return (cd, End::Service),
            }
        }
        if armed {
            armed = false;
            let left = m.play_copy_loop(cd, head, latch);
            if left > 0 {
                cd = left;
            }
        }
    }
}

fn stop(_: &mut Machine, _: i32) -> Option<i32> {
    None
}

fn maybe_row<'a>(m: &'a Machine, shape: &Shape) -> Option<&'a EntryReport> {
    m.library.as_ref().unwrap().loops.row(shape.at(shape.head))
}

fn row<'a>(m: &'a Machine, shape: &Shape) -> &'a EntryReport {
    maybe_row(m, shape).expect("the loop was entered")
}

fn row_calls(m: &Machine, shape: &Shape) -> u64 {
    maybe_row(m, shape).map_or(0, |row| row.native.calls)
}

fn fallbacks(m: &Machine, shape: &Shape, reason: Reason) -> u64 {
    maybe_row(m, shape)
        .and_then(|row| row.fallbacks.get(reason.name()).copied())
        .unwrap_or(0)
}

/// Run the same call on a machine with the class and one with plain guest code, and check
/// they end alike.
#[allow(clippy::too_many_arguments)]
fn compare(
    guest: &mut Machine,
    host: &mut Machine,
    shape: &Shape,
    n: u32,
    dst: u32,
    src: u32,
    cd: i32,
    label: &str,
) -> (i32, End) {
    for m in [&mut *guest, &mut *host] {
        fill(m, src, dst, n, n as u8);
        (shape.setup)(&mut m.cpu, n, dst, src);
    }
    let want = translated(guest, shape, cd, false, &mut stop);
    let got = translated(host, shape, cd, true, &mut stop);
    assert_eq!(got, want, "{label}: end and countdown");
    assert_eq!(host.cpu, guest.cpu, "{label}: registers");
    assert_eq!(
        ram(host, &[(src, n), (dst, n)]),
        ram(guest, &[(src, n), (dst, n)]),
        "{label}: RAM"
    );
    assert_eq!(host.reservation, guest.reservation, "{label}: reservation");
    assert_eq!(host.time, guest.time, "{label}: time");
    want
}

#[test]
fn byte_copy_loops_match_guest_execution_and_take_the_host_copy_once_qualified() {
    for shape in shapes() {
        let mut guest = machine(Profile::GameCube, &shape.words);
        let mut host = machine(Profile::GameCube, &shape.words);
        for n in [0, 1, 15, 16, 31, 32, 33, 1000, 4099] {
            let n = n / shape.unroll * shape.unroll;
            if n == 0 && shape.entry == shape.head {
                // These forms run the body at least once.
                continue;
            }
            for offset in 0..4 {
                let label = format!("{}: {n} bytes, offset {offset}", shape.name);
                let (dst, src) = (DESTINATION + offset * 9, SOURCE + offset);
                let (_, end) = compare(&mut guest, &mut host, &shape, n, dst, src, PLENTY, &label);
                assert_eq!(end, End::Exit, "{label}");
            }
        }
        let row = row(&host, &shape);
        assert!(row.native.calls > 0, "{}: no host copy", shape.name);
        assert_eq!(row.initial_shadow.calls, 3, "{}", shape.name);
        assert_eq!(row.shadow_mismatches, 0, "{}", shape.name);
        assert_eq!(row.native.splits, 0, "{}", shape.name);
        assert!(row.native.bytes >= 1000, "{}", shape.name);
        assert_eq!(
            row.native.iterations * u64::from(shape.unroll),
            row.native.bytes,
            "{}",
            shape.name
        );
        assert!(
            fallbacks(&host, &shape, Reason::TooLittleWork) > 0,
            "{}",
            shape.name
        );
    }
}

#[test]
fn copies_end_where_the_countdown_runs_out_and_guest_code_meets_the_service_point() {
    let shape = &shapes()[1];
    let mut guest = machine(Profile::GameCube, &shape.words);
    let mut host = machine(Profile::GameCube, &shape.words);
    // Four instructions an iteration: 999 cycles leave room for 249 before the service point.
    for (call, cd) in [999, 1000, 1001, 1003, 1004, 1005, 4]
        .into_iter()
        .enumerate()
    {
        let label = format!("countdown {cd}");
        let src = SOURCE + call as u32;
        let (left, end) = compare(
            &mut guest,
            &mut host,
            shape,
            3000,
            DESTINATION,
            src,
            cd,
            &label,
        );
        assert_eq!(end, End::Service, "{label}");
        assert!(left <= 0, "{label}");
    }
    let row = row(&host, shape);
    assert!(row.native.splits > 0);
    assert_eq!(row.native.splits, row.native.calls);
    assert_eq!(row.initial_shadow.splits, 3);
    assert!(
        fallbacks(&host, shape, Reason::Observation) > 0,
        "a countdown of 4 copies nothing"
    );
}

/// Copy `n` bytes with `shape` from `SOURCE` to destinations at the byte offsets `copied`
/// and `refused` from it, through the cached view and the uncached one, and check that the
/// first take the host copy once qualified and the second run the guest loop.
fn overlaps(shape: &Shape, n: u32, copied: &[i32], refused: &[i32]) {
    let mut guest = machine(Profile::GameCube, &shape.words);
    let mut host = machine(Profile::GameCube, &shape.words);
    let at = |offset: i32, view: u32| SOURCE.wrapping_add_signed(offset) + view;
    // Four calls in one view qualify the domain; the other view is a domain of its own.
    for view in [0, 0x4000_0000] {
        let before = row_calls(&host, shape);
        for (call, &offset) in copied.iter().cycle().take(5).enumerate() {
            let label = format!(
                "{}: copied at {offset:+} in view {view:#x}, call {call}",
                shape.name
            );
            compare(
                &mut guest,
                &mut host,
                shape,
                n,
                at(offset, view),
                SOURCE,
                PLENTY,
                &label,
            );
        }
        assert_eq!(
            row_calls(&host, shape),
            before + 2,
            "{}: view {view:#x}",
            shape.name
        );
    }
    for view in [0, 0x4000_0000] {
        for &offset in refused {
            let label = format!("{}: refused at {offset:+} in view {view:#x}", shape.name);
            let before = fallbacks(&host, shape, Reason::Alias);
            compare(
                &mut guest,
                &mut host,
                shape,
                n,
                at(offset, view),
                SOURCE,
                PLENTY,
                &label,
            );
            assert_eq!(
                fallbacks(&host, shape, Reason::Alias),
                before + 1,
                "{label}"
            );
        }
    }
}

#[test]
fn overlap_takes_the_host_copy_only_when_the_loop_never_reads_a_byte_it_wrote() {
    let all = shapes();
    // The first iteration runs as guest code, so the spans the host would copy start one
    // iteration in; each refused offset still overlaps there.
    // Walking up: the destination below the source is copied, above it or on it is not.
    overlaps(&all[0], 300, &[-5, -100, -7, -1], &[3, 1, 200, 0]);
    overlaps(&all[3], 300, &[-1, -2, -3, -20], &[1, 2, 0]);
    // Walking down: the destination above the source is copied, below it or on it is not.
    overlaps(&all[4], 300, &[5, 100, 7, 1], &[-3, -1, -200, 0]);
}

#[test]
fn returning_to_a_qualified_mapping_needs_no_shadow() {
    let shape = &shapes()[0];
    let mut guest = machine(Profile::GameCube, &shape.words);
    let mut host = machine(Profile::GameCube, &shape.words);
    // The source alternates between the cached and the uncached view, two domains.
    for call in 0..40 {
        let view = if call % 2 == 1 { 0x4000_0000 } else { 0 };
        let label = format!("call {call}");
        let (dst, src) = (DESTINATION + call % 5, SOURCE + view + call % 3);
        compare(&mut guest, &mut host, shape, 100, dst, src, PLENTY, &label);
    }
    let row = row(&host, shape);
    assert_eq!(row.periodic_shadow.calls, 0);
    assert_eq!(row.initial_shadow.calls, 6);
    assert_eq!(row.native.calls, 34);
}

#[test]
fn wii_mem2_and_bank_crossing_copies_match() {
    let shape = &shapes()[0];
    let mut guest = machine(Profile::Wii, &shape.words);
    let mut host = machine(Profile::Wii, &shape.words);
    // Each pairing of banks is its own domain: four calls qualify it and take the host copy.
    for (index, (dst, src)) in [
        (0x9010_0000, SOURCE),
        (DESTINATION, 0x9030_0000),
        (0x9010_0040, 0x9030_0003),
    ]
    .into_iter()
    .enumerate()
    {
        let before = row_calls(&host, shape);
        for call in 0..4 {
            let label = format!("MEM2 case {index} call {call}");
            compare(
                &mut guest,
                &mut host,
                shape,
                777,
                dst + call * 5,
                src,
                PLENTY,
                &label,
            );
        }
        assert_eq!(row_calls(&host, shape), before + 1, "MEM2 case {index}");
    }
}

pub(super) fn fingerprint(m: &Machine) -> Vec<u64> {
    m.render_output.as_ref().unwrap().ram.fingerprint_for_test()
}

#[test]
fn output_watched_destinations_get_the_stamps_and_disarms_of_byte_stores() {
    struct Discard;
    impl crate::rendering::Sink for Discard {
        fn submit(&mut self, _: crate::rendering::Command) {}
    }
    let all = shapes();
    for shape in [&all[0], &all[4], &all[3]] {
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
            for (call, (offset, n)) in [(5, 200), (0, 100), (33, 1001), (7, 4096), (100, 40)]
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
                    // Texture blocks, which runs stamp ahead, from a third in to past the end.
                    output.watch_texture_for_test(physical(dst) + n / 3, n as usize);
                }
                let n = n / shape.unroll * shape.unroll;
                compare(
                    &mut guest,
                    &mut host,
                    shape,
                    n,
                    dst,
                    SOURCE + call as u32,
                    PLENTY,
                    &label,
                );
                assert_eq!(
                    fingerprint(&host),
                    fingerprint(&guest),
                    "{label}: watch state"
                );
            }
            assert!(
                row(&host, shape).native.calls > 0,
                "{} {profile:?}: {}",
                shape.name,
                serde_json::to_string(row(&host, shape)).unwrap()
            );
        }
    }
}

#[test]
fn spans_outside_plain_ram_and_pending_copies_run_as_guest_code() {
    struct Discard;
    impl crate::rendering::Sink for Discard {
        fn submit(&mut self, _: crate::rendering::Command) {}
    }
    let shape = &shapes()[0];
    let (head, latch) = (shape.at(shape.head), shape.at(shape.latch));
    let mut m = machine(Profile::GameCube, &shape.words);
    m.set_render_sink(crate::RenderMode::Mirror, Discard);
    m.refresh_limits(u64::MAX);
    let attempt = |m: &mut Machine, dst: u32, src: u32, reason: Reason| {
        (shape.setup)(&mut m.cpu, 256, dst, src);
        m.cpu.pc = head;
        let before = m.cpu.clone();
        let count = fallbacks(m, shape, reason);
        assert_eq!(m.play_copy_loop(PLENTY, head, latch), 0, "{reason:?}");
        assert_eq!(m.cpu, before, "{reason:?}: registers untouched");
        assert_eq!(fallbacks(m, shape, reason), count + 1, "{reason:?}");
    };
    // The cached view maps 256 MiB; MEM1 ends at 24 MiB.
    attempt(&mut m, 0x817f_ff80, SOURCE, Reason::Region);
    attempt(&mut m, DESTINATION, 0x817f_ffc0, Reason::Region);
    // Hardware registers.
    attempt(&mut m, 0xcc00_5000, SOURCE, Reason::Region);
    // No translation.
    attempt(&mut m, 0x4000_0000, SOURCE, Reason::Fault);
    attempt(&mut m, DESTINATION, 0x7fff_ff80, Reason::Fault);
    // A pending copy over either span.
    for (dst, src) in [(DESTINATION, SOURCE), (SOURCE + 0x1000, DESTINATION)] {
        m.render_output
            .as_mut()
            .unwrap()
            .add_pending_copy_for_test(physical(DESTINATION) + 128, 64);
        attempt(&mut m, dst, src, Reason::PendingCopy);
        m.render_output
            .as_mut()
            .unwrap()
            .clear_pending_copies_for_test();
    }
    // Requested observation.
    m.enable_gx_coverage();
    attempt(&mut m, DESTINATION, SOURCE, Reason::Observation);
}

#[test]
fn recognition_follows_the_instructions_not_their_registers_or_place() {
    let shape = |words: &[u32]| {
        let base = 0x10_0000;
        mem_loop(base, base + 4 * (words.len() as u32 - 1), |at| {
            words.get(((at - base) / 4) as usize).copied()
        })
    };
    let recognised = |words: &[u32]| shape(words).is_some();
    // The emitter's gates: CTR, the recording decrement to zero, none for a pointer bound.
    let minimum = MEM_LOOP_MIN_BYTES;
    let gates: Vec<_> = shapes()
        .iter()
        .map(|s| shape(&s.words).unwrap().gate)
        .collect();
    assert_eq!(
        gates,
        [
            Some(MemLoopGate::Ctr { minimum }),
            Some(MemLoopGate::Difference {
                a: (Some(5), -1),
                b: (None, 0),
                negate: false,
                below: minimum - 1,
            }),
            None,
            Some(MemLoopGate::Ctr {
                minimum: minimum / 2
            }),
            Some(MemLoopGate::Ctr { minimum }),
            Some(MemLoopGate::Ctr { minimum }),
        ]
    );
    for shape in shapes() {
        assert!(recognised(&shape.words), "{}", shape.name);
    }
    // A copy unrolled with update forms retires 2.5 instructions a byte; the fill-only
    // instruction bound must not raise its 64-byte minimum.
    assert_eq!(
        shape(&[
            lbzu(7, 1, 4),
            lbzu(8, 1, 4),
            stbu(7, 1, 3),
            stbu(8, 1, 3),
            bdnz(-4)
        ])
        .unwrap()
        .gate,
        Some(MemLoopGate::Ctr {
            minimum: minimum / 2
        })
    );
    let lhzu = |rt, imm, ra| d(41, rt, ra, imm);
    let sthu = |rs, imm, ra| d(45, rs, ra, imm);
    let stw = |rs, imm, ra| d(36, rs, ra, imm);
    for (words, label) in [
        (vec![lhzu(0, 2, 4), sthu(0, 2, 3), bdnz(-2)], "halfwords"),
        (
            vec![lbzu(0, 1, 4), stbu(0, 1, 3), stw(0, 0, 7), bdnz(-3)],
            "an extra store",
        ),
        (
            vec![lbzu(0, 1, 4), stbu(5, 1, 3), bdnz(-2)],
            "stores another register",
        ),
        (
            vec![lbzu(0, 2, 4), stbu(0, 1, 3), bdnz(-2)],
            "strides differ",
        ),
        (
            vec![lbzu(0, 1, 4), 0x4800_0001, stbu(0, 1, 3), bdnz(-3)],
            "a call",
        ),
        (
            vec![lbzu(0, 1, 4), stbu(0, 1, 3), 0x4280_fff8],
            "an unconditional decrement",
        ),
    ] {
        assert!(!recognised(&words), "{label}");
    }
}

#[test]
fn patched_loops_are_proved_again_and_qualified_loops_shadow_every_1024_calls() {
    let shape = &shapes()[0];
    let (head, latch) = (shape.at(shape.head), shape.at(shape.latch));
    let mut guest = machine(Profile::GameCube, &shape.words);
    let mut host = machine(Profile::GameCube, &shape.words);
    for call in 0..1030 {
        let src = SOURCE + (call % 7);
        compare(
            &mut guest,
            &mut host,
            shape,
            80,
            DESTINATION,
            src,
            PLENTY,
            "cadence",
        );
    }
    let row = row(&host, shape);
    assert_eq!(row.initial_shadow.calls, 3);
    assert_eq!(row.periodic_shadow.calls, 1);
    assert_eq!(row.native.calls, 1030 - 4);
    // Patch the store to a halfword and invalidate: the loop is no longer a byte copy.
    for m in [&mut guest, &mut host] {
        let sthu = d(45, 0, 3, 1);
        m.write_physical(physical(shape.at(1)), &sthu.to_be_bytes())
            .unwrap();
        State::invalidate(m, shape.at(1)).unwrap();
        m.fetch(shape.at(1)).unwrap();
    }
    (shape.setup)(&mut host.cpu, 80, DESTINATION, SOURCE);
    host.cpu.pc = head;
    assert_eq!(host.play_copy_loop(PLENTY, head, latch), 0);
    assert_eq!(fallbacks(&host, shape, Reason::Structure), 1);
    let report = &host.library.as_ref().unwrap().report;
    assert_eq!(report.fallbacks.get(Reason::CodeChange.name()), Some(&1));
    // Back to the byte store: the loop proved from the patched code goes as well.
    host.write_physical(physical(shape.at(1)), &shape.words[1].to_be_bytes())
        .unwrap();
    State::invalidate(&mut host, shape.at(1)).unwrap();
    host.fetch(shape.at(1)).unwrap();
    host.cpu.pc = head;
    host.play_copy_loop(PLENTY, head, latch);
    assert_eq!(fallbacks(&host, shape, Reason::Structure), 1);
}

/// The emitter's test of `gate` against the registers at the loop head.
pub(super) fn gate_passes(gate: MemLoopGate, cpu: &Cpu) -> bool {
    match gate {
        MemLoopGate::Ctr { minimum } => cpu.ctr >= minimum,
        MemLoopGate::Difference {
            a,
            b,
            negate,
            below,
        } => {
            let value = |(base, offset): (Option<u8>, i32)| {
                base.map_or(0, |reg| cpu.gpr[reg as usize])
                    .wrapping_add_signed(offset)
            };
            let (a, b) = (value(a), value(b));
            let difference = if negate {
                b.wrapping_sub(a)
            } else {
                a.wrapping_sub(b)
            };
            difference >= below
        }
    }
}

#[test]
fn the_emitters_gate_skips_only_entries_the_runtime_rejects_as_below_break_even() {
    let all = shapes();
    // The register holding the count, for the forms with a gate.
    for (shape, count) in [(&all[0], None), (&all[1], Some(5)), (&all[3], None)] {
        let gate = mem_loop(shape.at(shape.head), shape.at(shape.latch), |at| {
            shape.words.get(((at - CODE) / 4) as usize).copied()
        })
        .unwrap()
        .gate
        .unwrap();
        let (head, latch) = (shape.at(shape.head), shape.at(shape.latch));
        let mut m = machine(Profile::GameCube, &shape.words);
        let minimum = MEM_LOOP_MIN_BYTES.div_ceil(shape.unroll);
        let values = [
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
        ];
        for value in values {
            (shape.setup)(&mut m.cpu, 64, DESTINATION, SOURCE);
            match count {
                Some(reg) => m.cpu.gpr[reg] = value,
                None => m.cpu.ctr = value,
            }
            m.cpu.pc = head;
            let passes = gate_passes(gate, &m.cpu);
            let rejected = |m: &Machine| {
                fallbacks(m, shape, Reason::TooLittleWork) + fallbacks(m, shape, Reason::Inputs)
            };
            let before = rejected(&m);
            let left = m.play_copy_loop(PLENTY, head, latch);
            let label = format!("{}: count {value:#x}", shape.name);
            if !passes {
                assert_eq!(
                    (left, rejected(&m)),
                    (0, before + 1),
                    "{label}: skipped but copied"
                );
            }
            if (minimum..=1000).contains(&value) {
                assert!(passes, "{label}: enough iterations, but skipped");
            }
        }
    }
}

#[test]
fn a_loop_whose_instructions_could_not_all_be_read_is_discovered_again() {
    let shape = &shapes()[0];
    let head = shape.at(shape.head);
    let mut m = machine(Profile::GameCube, &shape.words);
    // A latch before the head reads no instructions.
    for _ in 0..2 {
        assert_eq!(m.play_copy_loop(PLENTY, head, head - 4), 0);
        State::invalidate(&mut m, CODE).unwrap();
        m.fetch(CODE).unwrap();
    }
    assert_eq!(fallbacks(&m, shape, Reason::Structure), 2);
    // The proper latch proves the loop again.
    (shape.setup)(&mut m.cpu, 64, DESTINATION, SOURCE);
    m.cpu.pc = head;
    m.play_copy_loop(PLENTY, head, shape.at(shape.latch));
    assert_eq!(row(&m, shape).initial_shadow.calls, 1);
}

/// The host cost of an entry, not a fixture. Run it optimised, on its own:
/// `cargo test --release -p alchemii-runtime --lib copy_loop_entry_cost -- --ignored --nocapture`.
/// It prints nanoseconds and 2.4 GHz cycles per call and per byte for qualified entries of the
/// two counted forms, with the output mirror attached and nothing watched, as a game runs:
/// `steady` keeps one mapping, `alternating` switches the source between two views each
/// call, as a loop copying from two kinds of buffer does.
#[test]
#[ignore]
fn copy_loop_entry_cost() {
    use std::time::Instant;
    struct Discard;
    impl crate::rendering::Sink for Discard {
        fn submit(&mut self, _: crate::rendering::Command) {}
    }
    const HZ: f64 = 2.4e9;
    let all = shapes();
    for shape in [&all[0], &all[1]] {
        let (head, latch) = (shape.at(shape.head), shape.at(shape.latch));
        for alternating in [false, true] {
            for n in [16, 64, 96, 128, 256, 1024] {
                let mut m = machine(Profile::GameCube, &shape.words);
                m.set_render_sink(crate::RenderMode::Mirror, Discard);
                m.refresh_limits(u64::MAX);
                let source = |call: u32| {
                    SOURCE
                        + (call & 3)
                        + if alternating && call & 1 != 0 {
                            0x4000_0000
                        } else {
                            0
                        }
                };
                let call = |m: &mut Machine, index: u32| {
                    (shape.setup)(&mut m.cpu, n, DESTINATION + (index & 7), source(index));
                    m.cpu.pc = head;
                    std::hint::black_box(m.play_copy_loop(PLENTY, head, latch))
                };
                // Qualify both views.
                for index in 0..16 {
                    call(&mut m, index);
                }
                let calls = (4_000_000 / (n + 64)).max(2000);
                let start = Instant::now();
                for index in 0..calls {
                    call(&mut m, index);
                }
                let ns = start.elapsed().as_secs_f64() * 1e9 / f64::from(calls);
                let row = row(&m, shape);
                println!(
                    "{:<40} {:<11} {n:>5} B: {ns:8.1} ns {:8.0} cycles/call {:6.2} cycles/B  native {} shadows {}",
                    shape.name,
                    if alternating { "alternating" } else { "steady" },
                    ns * HZ / 1e9,
                    ns * HZ / 1e9 / f64::from(n),
                    row.native.calls,
                    row.initial_shadow.calls + row.periodic_shadow.calls,
                );
            }
        }
    }
}

#[cfg(feature = "play-layout")]
mod events {
    use super::*;
    use crate::region_abi::{pprt_play_enter_slice, pprt_play_service, pprt_refresh_limits};

    const DEADLINE: u64 = 1 << 40;

    fn service(m: &mut Machine, cd: i32) -> Option<i32> {
        let (latch, head) = (CODE + 8, CODE);
        let fresh = pprt_play_service(m, cd, DEADLINE, latch, head);
        (fresh > 0).then_some(fresh)
    }

    /// Qualify the split domain on both machines alike.
    fn qualify(guest: &mut Machine, host: &mut Machine, shape: &Shape) {
        for call in 0..4 {
            let src = SOURCE + call;
            compare(
                guest,
                host,
                shape,
                3000,
                DESTINATION,
                src,
                1000,
                "qualify splits",
            );
        }
        assert!(row(host, shape).native.splits > 0);
    }

    /// Run `n` bytes in a slice on both machines, servicing events as Play v2 does, and check
    /// they end alike, with `end`.
    fn run_sliced(
        guest: &mut Machine,
        host: &mut Machine,
        shape: &Shape,
        n: u32,
        end: End,
        label: &str,
    ) {
        for m in [&mut *guest, &mut *host] {
            fill(m, SOURCE, DESTINATION, n, 3);
            (shape.setup)(&mut m.cpu, n, DESTINATION, SOURCE);
        }
        let mut ends = Vec::new();
        for (m, hook) in [(&mut *guest, false), (&mut *host, true)] {
            pprt_refresh_limits(m, DEADLINE);
            let cd = pprt_play_enter_slice(m, DEADLINE);
            assert!(cd > 0, "{label}: slice");
            ends.push(translated(m, shape, cd, hook, &mut service));
        }
        assert_eq!(ends[0], ends[1], "{label}: end and countdown");
        assert_eq!(ends[0].1, end, "{label}: how the run ends");
        assert_eq!(host.cpu, guest.cpu, "{label}: registers");
        assert_eq!(host.time, guest.time, "{label}: time");
        assert_eq!(
            ram(host, &[(SOURCE, n), (DESTINATION, n)]),
            ram(guest, &[(SOURCE, n), (DESTINATION, n)]),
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
        let resumed = host.cpu.spr[26];
        assert_eq!(resumed, CODE, "it interrupts at the loop head");
        let copied = 20_000 - host.cpu.ctr;
        assert!(copied > 100 && copied < 19_000, "mid-loop: {copied} bytes");
        assert!(
            row(&host, shape).native.splits > splits,
            "the host copy split"
        );
    }

    #[test]
    fn a_dma_completing_inside_the_loop_lands_between_the_same_iterations() {
        struct Silent;
        impl crate::Host for Silent {}
        let shape = &shapes()[0];
        let mut guest = machine(Profile::GameCube, &shape.words);
        let mut host = machine(Profile::GameCube, &shape.words);
        for m in [&mut guest, &mut host] {
            m.attach_gamecube(crate::HardwareConfig::default(), Vec::new(), None, Silent);
            m.refresh_limits(u64::MAX);
        }
        qualify(&mut guest, &mut host, shape);
        let splits = row(&host, shape).native.splits;
        // 20,000 bytes take about 60,000 cycles. 4 KiB from auxiliary RAM at 2.5 MB/s
        // lands after about 25,000, well ahead of the copy, in the source it has yet to read.
        let n = 20_000;
        let ahead = 12_288;
        let target = physical(SOURCE) + ahead;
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
        // The completion is serviced inside the loop, which then runs to its end.
        run_sliced(&mut guest, &mut host, shape, n, End::Exit, "DMA");
        let copied = host.ram_backing(physical(DESTINATION), n as usize).unwrap();
        let landed = ahead as usize..ahead as usize + 4096;
        assert!(
            copied[landed.clone()].iter().all(|&byte| byte == 0),
            "copied after the DMA landed"
        );
        assert!(
            copied[..landed.start]
                .iter()
                .chain(&copied[landed.end..])
                .all(|&byte| byte != 0),
            "the rest copied from the pattern"
        );
        assert!(
            row(&host, shape).native.splits > splits,
            "the host copy split"
        );
    }
}
