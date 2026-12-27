#![allow(clippy::unwrap_used)]
use std::cell::Cell;

use super::*;
use crate::memory::MEM2_FAST_LEN;
use crate::{
    Config, HardwareConfig, Machine, NullBus, Profile, Stop,
    hw::{self, DSP},
    ppc::{Access, MSR_DR, State, Store},
};

thread_local! {
    /// Refuse views to this thread, as a system with an address limit does.
    pub(crate) static REFUSE: Cell<bool> = const { Cell::new(false) };
}

const MEM2: u32 = 0x1000_0000;
/// Physical addresses at both ends of the banks and between them.
const PLACES: [u32; 6] = [
    0,
    0x1000,
    MEM1_LEN as u32 - 64,
    MEM2,
    MEM2 + 0x0123_4560,
    MEM2 + MEM2_FAST_LEN as u32 - 64,
];

fn machine() -> Machine {
    let config = Config {
        core_hz: 1_000_000,
        ..Config::new(Profile::Wii)
    };
    let mut m = Machine::new(config, NullBus);
    let hardware = HardwareConfig {
        disc_bytes_per_second: 32_000,
        ..HardwareConfig::default()
    };
    m.attach_gamecube(hardware, vec![], None, hw::SilentHost);
    m.map_boot_memory();
    m.cpu.msr = MSR_DR;
    m.refresh_limits(u64::MAX);
    m
}

/// What Play code reads at a guest address.
fn view<const N: usize>(base: u64, address: u32) -> [u8; N] {
    assert_ne!(base, 0);
    // SAFETY: Every guest address and 16 MiB after the last are readable in a view.
    unsafe { ((base + u64::from(address)) as *const [u8; N]).read_volatile() }
}

/// The bytes at a physical address, which both mirrors must show.
fn mirrors<const N: usize>(m: &Machine, physical: u32) -> [u8; N] {
    let base = m.mem1.views().0;
    let cached = view(base, 0x8000_0000 | physical);
    assert_eq!(cached, view(base, 0xc000_0000 | physical), "{physical:#x}");
    cached
}

fn store(m: &mut Machine, address: u32, value: u32) {
    let access = Access { address, width: 4 };
    let value = value.into();
    m.store(Store { access, value }).unwrap();
}

fn bytes(seed: u32) -> [u8; 64] {
    std::array::from_fn(|i| (seed as usize * 7 + i * 3 + 1) as u8)
}

#[test]
fn both_mirrors_show_what_the_runtime_writes() {
    let mut m = machine();
    for (seed, at) in (0..).zip(PLACES) {
        m.write_physical(at, &bytes(seed)).unwrap();
    }
    for (seed, at) in (0..).zip(PLACES) {
        assert_eq!(mirrors(&m, at), bytes(seed));
        assert_eq!(m.ram(at, 64), Some(bytes(seed).as_slice()));
    }
}

#[test]
fn both_mirrors_show_stores_through_either() {
    let mut m = machine();
    for at in PLACES {
        for (mirror, value) in [(0x8000_0000, 0x1234_5678), (0xc000_0000, 0x9abc_def0)] {
            store(&mut m, mirror | at, value);
            assert_eq!(mirrors(&m, at), value.to_be_bytes());
        }
    }
    // Compiled stores write through these.
    #[cfg(feature = "play-layout")]
    {
        let banks = [m.region_pointers.mem1, m.region_pointers.mem2];
        for (at, bank) in [(0x1000, banks[0]), (MEM2 + 0x1000, banks[1])] {
            // SAFETY: The start of a bank of this machine, which nothing borrows.
            unsafe { ((bank + 0x1000) as *mut u8).write_volatile(0x77) };
            assert_eq!(mirrors(&m, at), [0x77]);
            assert_eq!(m.ram(at, 1), Some([0x77].as_slice()));
        }
    }
}

#[test]
fn both_mirrors_show_a_restored_state() {
    let mut m = machine();
    for (seed, at) in (0..).zip(PLACES) {
        m.write_physical(at, &bytes(seed)).unwrap();
    }
    let state = m.save_state().unwrap();
    let mut other = machine();
    for m in [&mut m, &mut other] {
        for at in PLACES {
            m.write_physical(at, &[0xff; 64]).unwrap();
        }
        m.restore_state(&state).unwrap();
        for (seed, at) in (0..).zip(PLACES) {
            assert_eq!(mirrors(m, at), bytes(seed));
        }
    }
}

#[test]
fn both_mirrors_show_sound_memory_copies() {
    let mut m = machine();
    for at in [0x1000, MEM2 + 0x1000] {
        m.write_physical(at, &bytes(5)).unwrap();
        // To the sound processor's memory, and back to another place.
        for (main, count) in [(at, 64), (at + 0x100, 0x8000_0040)] {
            let base = 0xc000_0000 | DSP;
            for (offset, value) in [(0x20, main), (0x24, 0), (0x28, count)] {
                store(&mut m, base + offset, value);
            }
            m.cpu.pc = 0x4000;
            m.write_physical(0x4000, &0x4800_0000u32.to_be_bytes())
                .unwrap();
            assert_eq!(m.run(10), Stop::Budget);
        }
        assert_eq!(mirrors(&m, at + 0x100), bytes(5));
    }
}

/// The disc, the network and the other devices of a Wii write RAM through these.
#[test]
fn both_mirrors_show_what_devices_write() {
    let mut m = machine();
    for (seed, at) in (0..).zip(PLACES) {
        m.with_hardware(|_, cx| assert!(cx.write_ram(at, &bytes(seed))));
        assert_eq!(mirrors(&m, at), bytes(seed));
        m.with_hardware(|_, cx| cx.dma_slice(at, 64).unwrap().fill(seed as u8));
        assert_eq!(mirrors(&m, at), [seed as u8; 64]);
    }
}

#[test]
fn a_gamecube_has_no_view() {
    REFUSE.set(true); // It does not ask for one.
    let m = Machine::new(Config::new(Profile::GameCube), NullBus);
    REFUSE.set(false);
    assert_eq!(m.mem1.views(), (0, 0));
    assert_eq!((m.mem1.len(), m.mem2.len()), (MEM1_LEN, 0));
}

#[test]
fn both_mirrors_show_display_copies_and_what_graphics_read() {
    let mut m = machine();
    for (seed, at) in (0..).zip(PLACES) {
        m.with_hardware(|_, cx| cx.write_retained_copy(at, &bytes(seed)));
        assert_eq!(mirrors(&m, at), bytes(seed));
        store(&mut m, 0x8000_0000 | at, 0x0102_0304);
        let read = m.with_hardware(|_, cx| cx.read_ram(at, 4).map(<[u8]>::to_vec));
        assert_eq!(read, Some(Some(vec![1, 2, 3, 4])));
        assert_eq!(mirrors(&m, at), [1, 2, 3, 4]);
    }
}

#[test]
fn everything_else_is_the_pattern() {
    let mut m = machine();
    m.write_physical(MEM1_LEN as u32 - 1, &[0]).unwrap();
    let (base, empty) = m.mem1.views();
    let ends = [
        0x8000_0000 + MEM1_LEN as u32,
        0x9000_0000 + MEM2_FAST_LEN as u32,
    ];
    for end in ends.into_iter().flat_map(|end| [end, end | 0x4000_0000]) {
        assert_eq!(view(base, end), [PATTERN; 8]);
        // A load across the end of a bank sees RAM first, so its value is no sure sign.
        assert_eq!(
            view(base, end - 4),
            [0, 0, 0, 0, PATTERN, PATTERN, PATTERN, PATTERN]
        );
    }
    // Low addresses, the other mirror's gap, devices, the last address.
    for at in [0, 0x1000, 0x7fff_fff8, 0xa000_0000, 0xcc00_3000, u32::MAX] {
        assert_eq!(view(base, at), [PATTERN; 8], "{at:#x}");
    }
    // No two banks are closer than `VIEW_GAP`.
    assert_eq!(0x9000_0000 - ends[0], VIEW_GAP);
    assert!(0xc000_0000 - ends[1] > VIEW_GAP);
    // Without translation nothing is RAM.
    for at in PLACES.map(|at| at | 0x8000_0000) {
        assert_eq!(view(empty, at), [PATTERN; 8]);
    }
}

#[cfg(feature = "play-layout")]
#[test]
fn a_load_uses_the_empty_view_while_translation_is_off() {
    let mut m = machine();
    let (base, empty) = m.mem1.views();
    assert_ne!(base, empty);
    assert_eq!(m.play_state.load_view, base);
    m.cpu.msr = 0;
    m.refresh_limits(u64::MAX);
    assert_eq!(m.play_state.load_view, empty);
    m.cpu.msr = MSR_DR;
    m.refresh_limits(u64::MAX);
    assert_eq!(m.play_state.load_view, base);
}

#[test]
fn ram_that_holds_the_pattern_loads_the_same() {
    let mut m = machine();
    for at in PLACES {
        m.write_physical(at, &[PATTERN; 64]).unwrap();
        for mirror in [0x8000_0000, 0xc000_0000] {
            for size in [1, 2, 4, 8] {
                let value = u64::from_be_bytes([PATTERN; 8]) >> (64 - 8 * size);
                assert_eq!(m.view_ram_load(mirror | at, size), Some(value));
            }
        }
    }
    // The last whole value of a bank, and one that starts in it and ends outside.
    let end = 0x8000_0000 + MEM1_LEN as u32;
    for size in [1, 2, 4, 8] {
        assert!(m.view_ram_load(end - size, size as usize).is_some());
        assert_eq!(m.view_ram_load(end - size + 1, size as usize), None);
    }
}

#[test]
fn a_machine_without_a_view_still_has_ram() {
    REFUSE.set(true);
    let mut m = machine();
    REFUSE.set(false);
    assert_eq!(m.mem1.views(), (0, 0));
    m.write_physical(0x1000, &bytes(1)).unwrap();
    store(&mut m, 0xd000_1000, 7);
    assert_eq!(m.ram(0x1000, 64), Some(bytes(1).as_slice()));
    assert_eq!(m.ram(MEM2 + 0x1000, 4), Some([0, 0, 0, 7].as_slice()));
}
