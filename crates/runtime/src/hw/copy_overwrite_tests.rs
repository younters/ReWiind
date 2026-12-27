//! Stores and host fills over part of a pending GX copy keep its other bytes pending. Each
//! case runs twice: on a machine that resolves every copy before the write, as per-store guest
//! execution would leave RAM, and on one that takes the write as it comes. RAM, later loads,
//! DMA reads and later copies must agree, and the deferred write must not read a copy back.

use crate::gfx::copy::CopyRows;
use crate::ppc::{Access, State as _, Store};
use crate::rendering::{Command, Copy, CopyPixels, Range, Rect, Sink};
use crate::{Config, HardwareConfig, Machine, NullBus, Profile, RenderMode};
use std::{cell::Cell, rc::Rc};

use super::SilentHost;

/// I8 texture copies 32 pixels wide: four 32-byte tiles to a 128-byte tile row.
const ROW: usize = 128;
const BASE: u32 = 0x0010_0000;
const AREA: usize = 0x1000;

struct Readback {
    reads: Rc<Cell<usize>>,
    retains: bool,
}

impl Sink for Readback {
    fn submit(&mut self, _: Command) {}

    fn retains_overlapping_copies(&self, _: [u32; 2]) -> bool {
        self.retains
    }

    fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
        self.reads.set(self.reads.get() + 1);
        let pixels = range.bytes;
        let mut rgba = Vec::with_capacity(pixels * 4);
        for pixel in 0..pixels {
            let value = (range.address as usize / 32 * 7 + pixel * 13) as u8;
            rgba.extend([value, value, value, 255]);
        }
        Some(CopyPixels {
            size: [32, pixels / 32],
            rgba,
        })
    }
}

struct Pair {
    deferred: Machine,
    reference: Machine,
    reads: Rc<Cell<usize>>,
}

fn machine(retains: bool) -> (Machine, Rc<Cell<usize>>) {
    let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
    m.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
    let reads = Rc::new(Cell::new(0));
    m.set_render_sink(
        RenderMode::External,
        Readback {
            reads: Rc::clone(&reads),
            retains,
        },
    );
    let canary: Vec<u8> = (0..AREA).map(|i| (i * 5 + 3) as u8).collect();
    m.write_physical(BASE, &canary).unwrap();
    (m, reads)
}

/// Issue a tight copy of `bytes` bytes to `destination`, as a BP copy write does.
fn issue(m: &mut Machine, destination: u32, bytes: usize) {
    issue_strided(m, destination, bytes, ROW);
}

/// Issue a copy of `bytes` bytes in 128-byte tile rows placed `stride` bytes apart.
fn issue_strided(m: &mut Machine, destination: u32, bytes: usize, stride: usize) {
    m.hardware_operation(0, |_, cx| {
        let mut output = cx.render_output.take().unwrap();
        let rows = CopyRows {
            last: bytes / ROW - 1,
            bytes: ROW,
        };
        let mut copy = Copy {
            pending_ram: true,
            state: alchemii_gx::State::from_register_words(
                &[0; alchemii_gx::State::REGISTER_SNAPSHOT_WORDS],
            )
            .unwrap(),
            control: 1 << 4,
            rect: Rect {
                x: 0,
                y: 0,
                width: 32,
                height: (bytes / 32) as u32,
            },
            destination,
            stride: stride as u32,
            range: None,
        };
        if output.may_have_pending_copy_dyn(destination, bytes) {
            output.prepare_copy(&copy, &rows, cx);
        }
        copy.range = Some(output.mark_pending_copy(
            destination,
            stride as u32,
            rows.last,
            rows.bytes,
            false,
            rows.last * stride + rows.bytes,
        ));
        output.track_copy(&copy, rows, cx);
        *cx.render_output = Some(output);
    })
    .unwrap();
}

fn pair(copies: &[(u32, usize)], retains: bool) -> Pair {
    let (mut deferred, reads) = machine(retains);
    let (mut reference, _) = machine(retains);
    for m in [&mut deferred, &mut reference] {
        for &(offset, bytes) in copies {
            issue(m, BASE + offset, bytes);
        }
    }
    reference.resolve_all_copies();
    reads.set(0);
    Pair {
        deferred,
        reference,
        reads,
    }
}

fn pending(m: &Machine) -> bool {
    m.render_output.as_ref().unwrap().has_pending_copies()
}

fn fill(m: &mut Machine, offset: u32, size: u32, value: u8) {
    m.fill_loop_store(BASE + offset, size, &[value; 4], &[(0, 4)], false);
}

fn store(m: &mut Machine, offset: u32, width: u8, value: u64) {
    m.store(Store {
        access: Access {
            address: BASE + offset,
            width,
        },
        value,
    })
    .unwrap();
}

fn load(m: &mut Machine, offset: u32, width: u8) -> u64 {
    m.load(Access {
        address: BASE + offset,
        width,
    })
    .unwrap()
}

fn dma_read(m: &mut Machine, offset: u32, len: usize) -> Vec<u8> {
    m.hardware_operation(0, |_, cx| {
        cx.read_dma_ram(BASE + offset, len).unwrap().to_vec()
    })
    .unwrap()
}

impl Pair {
    fn both(&mut self, mut write: impl FnMut(&mut Machine)) {
        write(&mut self.reference);
        write(&mut self.deferred);
    }

    /// Every byte once both machines resolve what they kept pending.
    fn assert_ram(&mut self, label: &str) {
        self.deferred.resolve_all_copies();
        self.reference.resolve_all_copies();
        let at = BASE as usize;
        let deferred = &self.deferred.mem1[at..at + AREA];
        let reference = &self.reference.mem1[at..at + AREA];
        let differ: Vec<usize> = (0..AREA).filter(|&i| deferred[i] != reference[i]).collect();
        assert!(
            differ.is_empty(),
            "{label}: {} bytes differ from {:#x} to {:#x}",
            differ.len(),
            differ[0],
            differ[differ.len() - 1]
        );
        assert!(!pending(&self.deferred), "{label}");
    }
}

#[test]
fn a_fill_spanning_two_copies_keeps_both_remainders_pending() {
    let mut p = pair(&[(0x400, 512), (0x600, 512)], true);
    p.both(|m| fill(m, 0x500, 0x200, 0xa5));
    assert_eq!(p.reads.get(), 0, "no readback at the fill");
    assert!(pending(&p.deferred));
    // Each surviving side, read by the CPU.
    for (offset, width) in [(0x4fc, 4), (0x700, 4), (0x5fe, 4), (0x7fc, 4)] {
        assert_eq!(
            load(&mut p.deferred, offset, width),
            load(&mut p.reference, offset, width),
            "load at {offset:#x}"
        );
    }
    assert_eq!(p.reads.get(), 2);
    p.assert_ram("two copies");
}

#[test]
fn stores_spanning_two_copies_keep_both_remainders_pending() {
    let mut p = pair(&[(0x400, 512), (0x600, 512)], true);
    // Unaligned words: one straddles the boundary and must reach both copies.
    for offset in (0x5f2..0x612).step_by(4) {
        p.both(|m| store(m, offset, 4, 0x1122_3344 + u64::from(offset)));
    }
    assert_eq!(p.reads.get(), 0);
    for (offset, width) in [(0x5ee, 4), (0x612, 4)] {
        assert_eq!(
            load(&mut p.deferred, offset, width),
            load(&mut p.reference, offset, width),
            "load at {offset:#x}"
        );
    }
    p.assert_ram("stores over two copies");
}

#[test]
fn a_fill_from_before_a_copy_into_it_keeps_its_suffix_pending() {
    let mut p = pair(&[(0x400, 512)], true);
    p.both(|m| fill(m, 0x380, 0x100, 0x5a));
    assert_eq!(p.reads.get(), 0);
    assert!(pending(&p.deferred));
    p.assert_ram("prefix from before");
}

#[test]
fn a_fill_from_inside_a_copy_past_its_end_keeps_its_prefix_pending() {
    let mut p = pair(&[(0x400, 512)], true);
    p.both(|m| fill(m, 0x540, 0x200, 0x5a));
    assert_eq!(p.reads.get(), 0);
    assert!(pending(&p.deferred));
    p.assert_ram("suffix past the end");
}

#[test]
fn a_middle_span_then_reads_of_both_sides() {
    let mut p = pair(&[(0x400, 512)], true);
    p.both(|m| fill(m, 0x480, 0x40, 0x77));
    assert_eq!(p.reads.get(), 0);
    // Bytes the fill replaced need no readback.
    assert_eq!(load(&mut p.deferred, 0x490, 4), 0x7777_7777);
    assert_eq!(p.reads.get(), 0);
    for (offset, width) in [(0x47c, 4), (0x4c0, 4), (0x47e, 4), (0x4be, 4), (0x400, 1)] {
        assert_eq!(
            load(&mut p.deferred, offset, width),
            load(&mut p.reference, offset, width),
            "load at {offset:#x}"
        );
    }
    assert_eq!(p.reads.get(), 1);
    p.assert_ram("middle span");
}

#[test]
fn descending_and_scattered_stores_keep_several_spans() {
    let mut p = pair(&[(0x400, 1024)], true);
    // Descending word stores make one growing span from its high end.
    for offset in (0x600..0x700).rev().step_by(4) {
        p.both(|m| store(m, offset - 3, 4, u64::from(offset)));
    }
    // Scattered bytes, each its own span.
    for offset in (0x420..0x5a0).step_by(32) {
        p.both(|m| store(m, offset, 1, 0x99));
    }
    assert_eq!(p.reads.get(), 0);
    assert_eq!(
        dma_read(&mut p.deferred, 0x5f0, 0x20),
        dma_read(&mut p.reference, 0x5f0, 0x20)
    );
    assert_eq!(p.reads.get(), 1);
    p.assert_ram("several spans");
}

#[test]
fn too_many_scattered_spans_read_the_copy_back() {
    let mut p = pair(&[(0x400, 2048)], true);
    for (n, offset) in (0x404..0xc00).step_by(16).enumerate() {
        p.both(|m| store(m, offset, 2, 0xbeef));
        assert_eq!(p.reads.get(), usize::from(n >= 32), "store {n}");
    }
    p.assert_ram("span limit");
}

#[test]
fn a_later_copy_over_a_partly_replaced_copy() {
    let mut p = pair(&[(0x400, 512)], true);
    p.both(|m| fill(m, 0x480, 0x40, 0x31));
    p.both(|m| issue(m, BASE + 0x500, 512));
    assert_eq!(p.reads.get(), 0);
    p.both(|m| fill(m, 0x5c0, 0x20, 0x32));
    assert_eq!(p.reads.get(), 0);
    p.assert_ram("later copy");
}

#[test]
fn dma_reads_a_partly_replaced_copy() {
    let mut p = pair(&[(0x400, 512)], true);
    p.both(|m| fill(m, 0x380, 0x140, 0x42));
    p.both(|m| fill(m, 0x580, 0x40, 0x43));
    assert_eq!(p.reads.get(), 0);
    assert_eq!(
        dma_read(&mut p.deferred, 0x300, 0x400),
        dma_read(&mut p.reference, 0x300, 0x400)
    );
    assert_eq!(p.reads.get(), 1);
    assert!(!pending(&p.deferred));
    p.assert_ram("DMA");
}

#[test]
fn a_fill_covering_one_copy_and_part_of_another() {
    let mut p = pair(&[(0x400, 256), (0x600, 512)], true);
    p.both(|m| fill(m, 0x3c0, 0x300, 0x11));
    assert_eq!(p.reads.get(), 0);
    assert_eq!(
        p.deferred
            .render_output
            .as_ref()
            .unwrap()
            .pending_copy_count_for_test(),
        1,
        "the covered copy is dropped"
    );
    p.assert_ram("covered and partial");
}

#[test]
fn overlapping_generations_both_record_the_write() {
    // The newer copy owns the overlap; the older one keeps the bytes on either side.
    let mut p = pair(&[(0x400, 1024), (0x500, 256)], true);
    p.both(|m| fill(m, 0x4c0, 0x100, 0x66));
    assert_eq!(p.reads.get(), 0);
    for (offset, width) in [(0x4bc, 4), (0x5c0, 4), (0x600, 4)] {
        assert_eq!(
            load(&mut p.deferred, offset, width),
            load(&mut p.reference, offset, width),
            "load at {offset:#x}"
        );
    }
    p.assert_ram("generations");
}

#[test]
fn a_sink_that_cannot_keep_a_partly_replaced_copy_reads_it_back() {
    let mut p = pair(&[(0x400, 512)], false);
    p.both(|m| fill(m, 0x480, 0x40, 0x21));
    assert_eq!(p.reads.get(), 1);
    p.assert_ram("no retention");
}

#[test]
fn a_fill_over_a_row_gap_of_a_strided_copy_keeps_its_rows_pending() {
    let (mut deferred, reads) = machine(true);
    let (mut reference, _) = machine(true);
    // Four 128-byte rows 256 bytes apart: 0x400..0x480, 0x500..0x580, 0x600..0x680, ...
    for m in [&mut deferred, &mut reference] {
        issue_strided(m, BASE + 0x400, 4 * ROW, 2 * ROW);
    }
    reference.resolve_all_copies();
    reads.set(0);
    let mut p = Pair {
        deferred,
        reference,
        reads,
    };
    // The end of row 0, the gap and the start of row 1.
    p.both(|m| fill(m, 0x460, 0xc0, 0x6d));
    assert_eq!(p.reads.get(), 0);
    assert!(pending(&p.deferred));
    // Bytes in the gap that the fill did not reach are plain RAM.
    assert_eq!(
        load(&mut p.deferred, 0x580, 4),
        load(&mut p.reference, 0x580, 4)
    );
    assert_eq!(p.reads.get(), 0);
    for (offset, width) in [(0x45c, 4), (0x520, 4), (0x600, 4), (0x57c, 4)] {
        assert_eq!(
            load(&mut p.deferred, offset, width),
            load(&mut p.reference, offset, width),
            "load at {offset:#x}"
        );
    }
    p.assert_ram("strided copy");
}
