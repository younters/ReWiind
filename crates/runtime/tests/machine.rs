#![cfg_attr(test, allow(clippy::unwrap_used))]

#[path = "machine/floating.rs"]
mod floating;
#[path = "machine/integer.rs"]
mod integer;
#[path = "machine/registers.rs"]
mod registers;
#[path = "machine/transfers.rs"]
mod transfers;

mod cpu_hot_path {
    include!("machine/cpu_hot_path.rs.txt");
}

use alchemii_runtime::{
    Bus, BusRead, BusWrite, Config, Event, Machine, NullBus, Profile, ReadRequest, Region,
    Relocation, RuntimeTable, Stop,
    ppc::{self, Access, Fault, State, Store},
};
use std::{cell::RefCell, rc::Rc};

const fn d(op: u32, t: u32, a: u32, imm: i32) -> u32 {
    op << 26 | t << 21 | a << 16 | (imm as u32 & 0xffff)
}

const fn x(t: u32, a: u32, b: u32, xo: u32, rc: bool) -> u32 {
    31 << 26 | t << 21 | a << 16 | b << 11 | xo << 1 | rc as u32
}

const fn branch(at: u32, to: u32, link: bool) -> u32 {
    0x4800_0000 | (to.wrapping_sub(at) & 0x03ff_fffc) | (link as u32)
}

fn bc(at: u32, to: u32, bo: u32, bi: u32) -> u32 {
    0x4000_0000 | bo << 21 | bi << 16 | (to.wrapping_sub(at) & 0xfffc)
}

const fn mtspr(r: u32, spr: u32) -> u32 {
    x(r, spr & 31, spr >> 5, 467, false)
}

const fn mfspr(r: u32, spr: u32) -> u32 {
    x(r, spr & 31, spr >> 5, 339, false)
}

fn machine() -> Machine {
    Machine::new(Config::new(Profile::GameCube), NullBus)
}

fn words(m: &mut Machine, address: u32, words: &[u32]) {
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_be_bytes()).collect();
    m.write_physical(address, &bytes).unwrap();
}

fn op(m: &mut Machine, word: u32) -> ppc::Result<()> {
    ppc::evaluate(m, &ppc::lower(word))
}

#[test]
fn integer_carry_overflow_cr_and_divide() {
    let mut m = machine();
    m.cpu.gpr[4] = u32::MAX;
    m.cpu.gpr[5] = 1;
    op(&mut m, x(3, 4, 5, 10, true)).unwrap(); // addc.
    assert_eq!(m.cpu.gpr[3], 0);
    assert_eq!(m.cpu.xer, ppc::XER_CA);
    assert_eq!(m.cpu.cr, 0x2000_0000);
    m.cpu.gpr[4] = i32::MAX as u32;
    op(&mut m, x(3, 4, 5, 266 + 512, true)).unwrap(); // addo.
    assert_eq!(m.cpu.gpr[3], 0x8000_0000);
    assert_eq!(m.cpu.cr, 0x9000_0000);
    assert_eq!(m.cpu.xer, ppc::XER_SO | ppc::XER_OV | ppc::XER_CA);
    op(&mut m, x(3, 5, 5, 266 + 512, true)).unwrap();
    assert_eq!(m.cpu.xer, ppc::XER_SO | ppc::XER_CA);
    assert_eq!(m.cpu.cr, 0x5000_0000);
    op(&mut m, x(3, 5, 5, 136, true)).unwrap(); // subfe., 1 - 1 = 0 with CA in
    assert_eq!(m.cpu.gpr[3], 0);
    assert_eq!(m.cpu.cr, 0x3000_0000);
    m.cpu.gpr[4] = 0x8000_0001;
    op(&mut m, x(4, 3, 1, 824, true)).unwrap(); // srawi r3,r4,1
    assert_eq!(m.cpu.gpr[3], 0xc000_0000);
    assert_eq!(m.cpu.xer, ppc::XER_SO | ppc::XER_CA);
    m.cpu.gpr[5] = 0;
    op(&mut m, x(3, 4, 5, 491 + 512, true)).unwrap(); // divwo.
    assert_eq!(m.cpu.gpr[3], u32::MAX);
    assert_eq!(m.cpu.cr, 0x9000_0000);
    op(&mut m, x(3, 4, 5, 459 + 512, true)).unwrap(); // divwuo.
    assert_eq!(m.cpu.gpr[3], 0);
    assert_eq!(m.cpu.cr, 0x3000_0000);
}

fn f(major: u32, t: u32, a: u32, b: u32, c: u32, xo: u32, record: bool) -> u32 {
    major << 26 | t << 21 | a << 16 | b << 11 | c << 6 | xo << 1 | u32::from(record)
}

#[test]
fn floating_rounding_fusion_and_paired_lanes() {
    let mut m = machine();
    m.cpu.msr = ppc::MSR_FP;
    m.cpu.spr[920] = ppc::HID2_PSE;
    m.cpu.fpr[4] = [1f64.to_bits(), 4f64.to_bits()];
    m.cpu.fpr[5] = [(2f64.powi(-24)).to_bits(), (-2f64).to_bits()];
    m.cpu.fpr[3][1] = 99f64.to_bits();
    op(&mut m, f(63, 3, 4, 5, 0, 21, false)).unwrap(); // fadd
    assert_eq!(
        m.cpu.fpr[3],
        [(1. + 2f64.powi(-24)).to_bits(), 99f64.to_bits()]
    );
    op(&mut m, f(59, 3, 4, 5, 0, 21, true)).unwrap(); // fadds.
    assert_eq!(m.cpu.fpr[3], [1f64.to_bits(); 2]); // exact tie, even mantissa
    assert_eq!(m.cpu.cr >> 24 & 15, 8); // FX sticky copied to CR1
    m.cpu.fpscr = 2; // +infinity
    op(&mut m, f(59, 3, 4, 5, 0, 21, false)).unwrap();
    assert_eq!(m.cpu.fpr[3], [(1. + 2f64.powi(-23)).to_bits(); 2]);
    assert_eq!(m.cpu.fpscr & 0x0006_0000, 0x0006_0000); // FR and FI
    m.cpu.fpscr = 0;
    op(&mut m, f(4, 3, 4, 5, 0, 21, false)).unwrap(); // ps_add
    assert_eq!(m.cpu.fpr[3], [1f64.to_bits(), 2f64.to_bits()]);

    // (1 + 2^-27)(1 - 2^-27) - 1 = -2^-54. Rounding the product
    // before adding would yield zero.
    m.cpu.fpr[4][0] = (1. + 2f64.powi(-27)).to_bits();
    m.cpu.fpr[6][0] = (1. - 2f64.powi(-27)).to_bits();
    m.cpu.fpr[5][0] = (-1f64).to_bits();
    op(&mut m, f(63, 3, 4, 5, 6, 29, false)).unwrap();
    assert_eq!(m.cpu.fpr[3][0], (-2f64.powi(-54)).to_bits());

    m.cpu.fpr[4][0] = 0x7ff0_0000_0000_0042;
    op(&mut m, f(63, 3, 4, 5, 0, 21, false)).unwrap();
    assert_eq!(m.cpu.fpr[3][0], 0x7ff8_0000_0000_0042);
    assert_eq!(m.cpu.fpscr & 0xa100_0000, 0xa100_0000);

    m.cpu.fpscr = 0;
    op(&mut m, f(63, 3, 0, 4, 0, 15, false)).unwrap();
    assert_eq!(m.cpu.fpr[3][0], 0xfff8_0000_8000_0000);
    m.cpu.fpscr = 0x80;
    m.cpu.fpr[3][0] = 7f64.to_bits();
    op(&mut m, f(63, 3, 0, 4, 0, 14, false)).unwrap();
    assert_eq!(m.cpu.fpr[3][0], 7f64.to_bits());
}

#[test]
fn quantized_load_and_store_and_reservation() {
    let mut m = machine();
    m.cpu.msr = ppc::MSR_FP;
    m.cpu.spr[920] = ppc::HID2_PSE;
    // Signed byte, load factor 2^-1 and store multiplier 2.
    m.cpu.spr[912] = 0x0106_0106;
    m.write_physical(0x2000, &[0xfc, 8]).unwrap();
    m.cpu.gpr[4] = 0x2000;
    op(&mut m, d(56, 3, 4, 0)).unwrap();
    assert_eq!(m.cpu.fpr[3], [(-2f64).to_bits(), 4f64.to_bits()]);
    op(&mut m, d(56, 3, 4, 0x8000)).unwrap();
    assert_eq!(m.cpu.fpr[3], [(-2f64).to_bits(), 1f64.to_bits()]);
    m.cpu.fpr[3] = [100f64.to_bits(), (-100f64).to_bits()];
    op(&mut m, d(60, 3, 4, 8)).unwrap();
    assert_eq!(m.ram(0x2008, 2).unwrap(), &[0x7f, 0x80]);

    m.cpu.gpr[5] = 0;
    op(&mut m, x(3, 4, 5, 20, false)).unwrap(); // lwarx
    m.write_physical(0x2010, &[1]).unwrap();
    op(&mut m, x(3, 4, 5, 150, true)).unwrap(); // stwcx.
    assert_eq!(m.cpu.cr >> 28, 0);
    op(&mut m, x(3, 4, 5, 20, false)).unwrap();
    m.cpu.gpr[3] = 0xdead_beef;
    op(&mut m, x(3, 4, 5, 150, true)).unwrap();
    assert_eq!(m.cpu.cr >> 28, 2);
    assert_eq!(m.ram(0x2000, 4).unwrap(), &[0xde, 0xad, 0xbe, 0xef]);
}

#[test]
fn time_exceptions_and_real_mode_handler() {
    let mut m = machine();
    let code = vec![d(14, 3, 3, 1); 100_000];
    words(&mut m, 0x2000, &code);
    words(&mut m, 0x500, &[d(14, 7, 0, 42), 0x4c00_0064]);
    m.cpu.pc = 0x2000;
    m.cpu.msr = ppc::MSR_EE;
    m.cpu.spr[22] = u32::MAX; // Keep the decrementer from interrupting this external-event case.

    m.schedule(50_001, Event::External(true));
    m.schedule(51_201, Event::External(false));
    assert_eq!(m.run(51_202), Stop::Budget);
    let record = m.last_exception.unwrap();
    assert_eq!(record.kind, Fault::External);
    // The 25th service interval ends at 25 * 2048 = 51200.
    assert_eq!(record.time, 51_200);
    assert_eq!(record.srr0, 0x2000 + 4 * 51_200);
    assert_eq!(m.cpu.gpr[7], 42);
    assert_eq!(m.cpu.msr, ppc::MSR_EE);

    let mut m = machine();
    m.cpu.pc = 0x2000;
    words(
        &mut m,
        0x2000,
        &[
            d(14, 3, 0, 0),
            mtspr(3, 22),
            d(14, 3, 0, -1),
            mtspr(3, 22),
            x(4, 0, 0, 146, false),
        ],
    );
    assert_eq!(m.run(4), Stop::Budget);
    assert!(m.last_exception.is_none());
    m.cpu.gpr[4] = ppc::MSR_EE;
    assert_eq!(m.run(1), Stop::Budget);
    assert_eq!(m.cpu.pc, 0x900);
    assert_eq!(m.last_exception.unwrap().srr0, 0x2014);

    let mut m = machine();
    m.map_boot_memory();
    m.cpu.pc = 0x8000_2000;
    m.cpu.msr = ppc::MSR_FP | ppc::MSR_DR | ppc::MSR_IR | ppc::MSR_RI;
    let msr = m.cpu.msr;
    words(&mut m, 0x2000, &[0x4400_0002, d(33, 3, 4, 4)]);
    words(&mut m, 0xc00, &[0x4c00_0064]);
    m.cpu.gpr[4] = 0x4000_0000;
    assert_eq!(m.run(1), Stop::Budget);
    assert_eq!(m.cpu.pc, 0xc00);
    assert_eq!(m.cpu.msr & (ppc::MSR_DR | ppc::MSR_IR), 0);
    assert_eq!(m.cpu.spr[26], 0x8000_2004);
    assert_eq!(m.run(1), Stop::Budget);
    assert_eq!(m.cpu.msr, msr);
    assert_eq!(m.cpu.pc, 0x8000_2004);
    assert_eq!(m.run(1), Stop::Budget);
    assert_eq!(m.cpu.pc, 0x300);
    assert_eq!(m.cpu.spr[19], 0x4000_0004);
    assert_eq!(m.cpu.spr[18], 0x4000_0000);
    assert_eq!(m.cpu.gpr[4], 0x4000_0000);
    words(&mut m, 0x300, &[f(63, 1, 1, 1, 0, 21, false)]);
    assert_eq!(m.run(1), Stop::Budget);
    assert_eq!(m.cpu.pc, 0x800);
    assert_eq!(m.cpu.spr[26], 0x300);
}

struct Recorder(Rc<RefCell<Vec<(u32, u8, u32)>>>);
impl Bus for Recorder {
    fn read(&mut self, address: u32, width: u8) -> BusRead {
        self.0.borrow_mut().push((address, width, 0));
        BusRead::Value(0x0102_0304)
    }
    fn write(&mut self, address: u32, width: u8, value: u32) -> BusWrite {
        self.0.borrow_mut().push((address, width, value));
        BusWrite::Handled
    }
}

#[test]
fn bat_registers_protection_and_bus_width_order() {
    let records = Rc::new(RefCell::new(Vec::new()));
    let mut m = Machine::new(Config::new(Profile::Wii), Recorder(records.clone()));
    m.map_boot_memory();
    op(&mut m, mfspr(3, 287)).unwrap();
    assert_eq!(m.cpu.gpr[3], 0x0008_7102);
    m.cpu.msr = ppc::MSR_DR | ppc::MSR_FP;
    m.cpu.gpr[3] = 0x6000_0003; // 128 KiB, supervisor and user
    op(&mut m, mtspr(3, 536)).unwrap();
    m.cpu.gpr[3] = 0x0002_0002; // physical 0x20000, read/write
    op(&mut m, mtspr(3, 537)).unwrap();
    m.cpu.gpr[4] = 0x6000_1010;
    m.cpu.gpr[3] = 0x1234_abcd;
    op(&mut m, d(36, 3, 4, 0)).unwrap();
    assert_eq!(m.ram(0x21010, 4).unwrap(), &[0x12, 0x34, 0xab, 0xcd]);
    m.cpu.spr[537] = 0x0002_0001; // read only
    op(&mut m, d(32, 5, 4, 0)).unwrap();
    assert_eq!(m.cpu.gpr[5], 0x1234_abcd);
    assert_eq!(
        op(&mut m, d(36, 3, 4, 0)),
        Err(Fault::Storage {
            address: 0x6000_1010,
            cause: 0x0a00_0000,
            instruction: false,
        }
        .into())
    );
    m.cpu.msr &= !ppc::MSR_DR;
    m.cpu.gpr[4] = 0x21010;
    op(&mut m, d(32, 5, 4, 0)).unwrap();
    assert_eq!(m.cpu.gpr[5], 0x1234_abcd);
    m.cpu.gpr[4] = 0x0c00_0080;
    for (offset, width) in [(0, 1), (2, 2), (4, 4), (8, 8)] {
        let access = Access {
            address: m.cpu.gpr[4] + offset,
            width,
        };
        m.load(access).unwrap();
        m.store(Store {
            access,
            value: 0x0706_0504_0302_0100,
        })
        .unwrap();
    }
    assert_eq!(
        *records.borrow(),
        [
            (0x0c00_0080, 1, 0),
            (0x0c00_0080, 1, 0),
            (0x0c00_0082, 2, 0),
            (0x0c00_0082, 2, 0x100),
            (0x0c00_0084, 4, 0),
            (0x0c00_0084, 4, 0x0302_0100),
            (0x0c00_0088, 4, 0),
            (0x0c00_008c, 4, 0),
            (0x0c00_0088, 4, 0x0706_0504),
            (0x0c00_008c, 4, 0x0302_0100),
        ]
    );
}

fn test_entry(m: &mut Machine, id: u32, deadline: u64) {
    if id == 1 {
        m.compiled_relocated(deadline);
        return;
    }
    m.compiled_instruction(deadline, 0, |m| match id {
        2 => {
            m.cpu.gpr[3] = 17;
            m.cpu.pc += 4;
            Ok(())
        }
        3 => {
            m.cpu.pc = m.cpu.lr;
            Ok(())
        }
        _ => unreachable!(),
    });
}

static CODE: RuntimeTable = RuntimeTable {
    version: alchemii_runtime::INTERFACE_VERSION,
    regions: &[Region {
        module: 0,
        section: 0,
        address: Some(0x1000),
        original: &[0x38, 0x60, 0, 17, 0x4e, 0x80, 0, 0x20],
        entries: &[0, 0, 0, 2, 0, 0, 0, 3],
        relocations: &[],
        unresolved_offset: None,
        run: test_entry,
    }],
};

#[test]
fn compiled_special_registers_match_fallback() {
    const BASE: u32 = 0x1000;
    const WRITE: [u32; 14] = [
        912, 913, 914, 915, 916, 917, 918, 919, 26, 27, 272, 273, 274, 275,
    ];
    const READ: [u32; 2] = [18, 19];
    const MTMSR: u32 = x(4, 0, 0, 146, false);
    const PROGRAM: [[u8; 4]; 17] = {
        let mut program = [[0; 4]; 17];
        let mut slot = 0;
        while slot < WRITE.len() {
            program[slot] = mtspr(4, WRITE[slot]).to_be_bytes();
            slot += 1;
        }
        while slot < WRITE.len() + READ.len() {
            program[slot] = mfspr(4, READ[slot - WRITE.len()]).to_be_bytes();
            slot += 1;
        }
        program[slot] = MTMSR.to_be_bytes();
        program
    };
    const ENTRIES: [[u8; 4]; PROGRAM.len()] = {
        let mut entries = [[0; 4]; PROGRAM.len()];
        let mut slot = 0;
        while slot < entries.len() {
            entries[slot] = (slot as u32 + 2).to_be_bytes();
            slot += 1;
        }
        entries
    };

    fn compiled(m: &mut Machine, id: u32, deadline: u64) {
        let slot = (id - 2) as usize;
        let pc = m.cpu.pc;
        let word = u32::from_be_bytes(PROGRAM[slot]);
        if word == MTMSR {
            let new_msr = m.cpu.gpr[4] & ppc::MSR_MASK;
            let old_msr = m.cpu.msr;
            let interval = m.region_interval();
            if m.fast_mtmsr_ee(1, new_msr) {
                m.cpu.pc = pc.wrapping_add(4);
                m.sync_region(
                    1,
                    if old_msr == new_msr {
                        (interval + 1) & 2047
                    } else {
                        0
                    },
                );
            } else {
                assert!(!m.compiled_instruction(deadline, word, |m| m.compiled_mtmsr(4)));
            }
            return;
        }
        if m.cpu.msr & ppc::MSR_PR != 0 {
            m.region_abort(deadline, 0, m.region_interval(), pc, 1 << 16, 0);
            return;
        }
        if let Some(&spr) = WRITE.get(slot) {
            let mask = if spr >= 912 { 0x3f07_3f07 } else { u32::MAX };
            m.cpu.spr[spr as usize] = m.cpu.gpr[4] & mask;
        } else {
            m.cpu.gpr[4] = m.cpu.spr[READ[slot - WRITE.len()] as usize];
        }
        m.cpu.pc = pc.wrapping_add(4);
        m.sync_region(1, m.region_interval() + 1);
    }

    static TABLE: RuntimeTable = RuntimeTable {
        version: alchemii_runtime::INTERFACE_VERSION,
        regions: &[Region {
            module: 0,
            section: 0,
            address: Some(BASE),
            original: PROGRAM.as_flattened(),
            entries: ENTRIES.as_flattened(),
            relocations: &[],
            unresolved_offset: None,
            run: compiled,
        }],
    };
    let run = |profile, slot, old_msr, value, event, decrementer, fallback, boundary| {
        let mut m = Machine::new(Config::new(profile), NullBus);
        m.install(&TABLE).unwrap();
        m.force_fallback(fallback);
        m.write_physical(BASE, PROGRAM.as_flattened()).unwrap();
        m.cpu.pc = BASE + slot as u32 * 4;
        m.cpu.msr = old_msr;
        m.cpu.gpr[4] = value;
        m.cpu.spr[18] = 0x8765_4321;
        m.cpu.spr[19] = 0x9854_1257;
        m.cpu.spr[22] = u32::MAX;
        if let Some((time, event)) = event {
            m.schedule(time, event);
        }
        if decrementer {
            m.cpu.spr[22] = 0;
            m.write_spr(22, u32::MAX).unwrap();
        }
        if boundary && !fallback {
            assert_eq!(m.run(0), Stop::Budget);
            m.region_abort(1, 0, 0, m.cpu.pc, 1 << 16, 0);
        } else {
            assert_eq!(m.run(1), Stop::Budget);
        }
        assert_eq!(m.time, 1);
        assert_eq!(m.translated, u64::from(!fallback));
        assert_eq!(m.fallback_counts().not_open_coded, 0);
        (
            m.cpu.pc,
            m.cpu.msr,
            m.cpu.gpr[4],
            m.cpu.spr,
            m.last_exception
                .map(|entry| (entry.kind, entry.time, entry.srr0, entry.srr1)),
        )
    };

    for profile in [Profile::GameCube, Profile::Wii] {
        for slot in 0..WRITE.len() + READ.len() {
            for old_msr in [0, ppc::MSR_PR] {
                let compiled = run(profile, slot, old_msr, u32::MAX, None, false, false, false);
                let fallback = run(profile, slot, old_msr, u32::MAX, None, false, true, false);
                assert_eq!(
                    compiled, fallback,
                    "{profile:?}, slot {slot}, MSR {old_msr:#x}"
                );
                if old_msr == ppc::MSR_PR {
                    assert_eq!(compiled.4.unwrap().0, Fault::Program(0x0004_0000));
                } else {
                    assert_eq!(compiled.4, None);
                    if let Some(&spr) = WRITE.get(slot) {
                        let expected = if spr >= 912 { 0x3f07_3f07 } else { u32::MAX };
                        assert_eq!(compiled.3[spr as usize], expected);
                    } else {
                        assert_eq!(compiled.2, compiled.3[READ[slot - WRITE.len()] as usize]);
                    }
                }
            }
        }
    }

    let slot = PROGRAM.len() - 1;
    let pc = BASE + slot as u32 * 4;
    for (old_msr, new_msr, event, fault) in [
        (ppc::MSR_EE, 0, None, None),
        (ppc::MSR_EE, 0, Some((1, Event::External(true))), None),
        (0, ppc::MSR_EE, None, None),
        (
            0,
            ppc::MSR_EE,
            Some((0, Event::External(true))),
            Some(Fault::External),
        ),
        (0, ppc::MSR_EE, None, Some(Fault::Decrementer)),
        (ppc::MSR_PR, ppc::MSR_EE, None, Some(ppc::PRIVILEGED)),
    ] {
        let run = |fallback, boundary| {
            run(
                Profile::GameCube,
                slot,
                old_msr,
                new_msr,
                event,
                fault == Some(Fault::Decrementer),
                fallback,
                boundary,
            )
        };
        let expected = run(true, false);
        assert_eq!(run(false, false), expected);
        assert_eq!(run(false, true), expected);
        assert_eq!(expected.4.map(|entry| entry.0), fault);
        if matches!(fault, Some(Fault::External | Fault::Decrementer)) {
            assert_eq!(expected.4.unwrap().1, 1);
            assert_eq!(expected.4.unwrap().2, pc + 4);
        }
    }
}

#[test]
fn old_instructions_remain_visible_until_alias_invalidation() {
    let mut m = machine();
    m.install(&CODE).unwrap();
    words(&mut m, 0x1000, &[d(14, 3, 0, 17), 0x4e80_0020]);
    m.cpu.pc = 0x1000;
    assert_eq!(m.run(1), Stop::Budget);
    assert_eq!(m.translated, 1);
    assert_eq!(m.cpu.gpr[3], 17);
    m.cpu.pc = 0x1000;
    words(&mut m, 0x1000, &[d(14, 3, 0, 19)]);
    m.run(1);
    assert_eq!(m.cpu.gpr[3], 17);

    m.map_boot_memory();
    m.cpu.msr = ppc::MSR_DR; // data alias, fetch remains real
    m.invalidate(0xc000_1000).unwrap();
    m.cpu.pc = 0x1000;
    m.run(1);
    assert_eq!(m.cpu.gpr[3], 19);
    assert_eq!(m.translated, 2);
    assert_eq!(m.fallback, 1);

    m.cpu.pc = 0x1000;
    words(&mut m, 0x1000, &[d(14, 3, 0, 29)]);
    m.run(1);
    assert_eq!(m.cpu.gpr[3], 19);
    m.write_spr(1008, 0x800).unwrap(); // HID0[ICFI] invalidates both native and lowered entries.
    m.cpu.pc = 0x1000;
    m.run(1);
    assert_eq!(m.cpu.gpr[3], 29);
}

const REL_BYTES: &[u8] = &[0x48, 0, 0, 0, 0x38, 0x60, 0, 17, 0x4e, 0x80, 0, 0x20];
static MODULE: RuntimeTable = RuntimeTable {
    version: alchemii_runtime::INTERFACE_VERSION,
    regions: &[
        Region {
            module: 7,
            section: 1,
            address: None,
            original: REL_BYTES,
            entries: &[0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3],
            relocations: &[Relocation {
                offset: 0,
                kind: 10,
                target_module: 8,
                target_section: 1,
                addend: 0,
            }],
            unresolved_offset: Some(4),
            run: test_entry,
        },
        Region {
            module: 8,
            section: 1,
            address: None,
            original: &[0x38, 0x60, 0, 17, 0x4e, 0x80, 0, 0x20],
            entries: &[0, 0, 0, 2, 0, 0, 0, 3],
            relocations: &[],
            unresolved_offset: None,
            run: test_entry,
        },
    ],
};

#[cfg(feature = "play-v2")]
#[test]
fn unbound_fallback_slots_preserve_neighbour_discovery_and_instruction_visibility() {
    let mut m = machine();
    m.install(&MODULE).unwrap();
    let base = 0x2000;
    words(
        &mut m,
        base,
        &[d(14, 4, 4, 1), d(14, 3, 0, 17), 0x4e80_0020],
    );
    for _ in 0..3 {
        m.cpu.pc = base;
        assert_eq!(m.run(1), Stop::Budget);
    }
    assert_eq!((m.cpu.gpr[4], m.fallback), (3, 3));
    assert_eq!(m.run(1), Stop::Budget);
    assert_eq!((m.cpu.gpr[3], m.translated), (17, 1));

    words(&mut m, base, &[d(14, 4, 4, 9)]);
    m.cpu.pc = base;
    m.run(1);
    assert_eq!(m.cpu.gpr[4], 4);
    m.invalidate(base).unwrap();
    m.cpu.pc = base;
    m.run(1);
    assert_eq!(m.cpu.gpr[4], 13);
}

#[test]
fn relocated_module_binds_two_instances_and_unresolved_handler() {
    let mut m = machine();
    m.install(&MODULE).unwrap();
    m.cpu.lr = 0x7000;
    for (source, target) in [(0x2000, 0x3000), (0x4000, 0x5000), (0x2000, 0x2004)] {
        // The guest copies the new entry words and flushes the same instruction line.
        let mut loader = Vec::new();
        m.cpu.gpr[3] = source;
        m.cpu.gpr[4] = branch(source, target, false);
        m.cpu.gpr[5] = d(14, 3, 0, 17);
        m.cpu.gpr[6] = 0x4e80_0020;
        m.cpu.gpr[7] = target;
        loader.extend([
            d(36, 4, 3, 0),
            d(36, 5, 3, 4),
            d(36, 6, 3, 8),
            x(0, 0, 3, 982, false),
        ]);
        if target != source + 4 {
            loader.extend([d(36, 5, 7, 0), d(36, 6, 7, 4), x(0, 0, 7, 982, false)]);
        }
        loader.push(branch(0x1000 + loader.len() as u32 * 4, source, false));
        m.invalidate(0x1000).unwrap();
        words(&mut m, 0x1000, &loader);
        m.cpu.pc = 0x1000;
        let prev = m.translated;
        m.run(loader.len() as u64 + 3);
        assert_eq!(m.translated - prev, 3);
        assert_eq!(m.cpu.gpr[3], 17);
        assert_eq!(m.cpu.pc, 0x7000);
    }
}

#[test]
fn multiple_relocated_instances_keep_entry_checks_across_restore() {
    use alchemii_runtime::{HardwareConfig, Host};

    struct Silent;
    impl Host for Silent {}

    const PHYSICAL: [u32; 2] = [0x2000, 0x4000];
    const ALIAS: u32 = 0x8000_0000;
    const PROGRAM: [[u8; 4]; 2] = [d(14, 7, 7, 1).to_be_bytes(), 0x4e80_0020u32.to_be_bytes()];
    static TABLE: RuntimeTable = RuntimeTable {
        version: alchemii_runtime::INTERFACE_VERSION,
        regions: &[Region {
            module: 7,
            section: 1,
            address: None,
            original: PROGRAM.as_flattened(),
            entries: [32u32.to_be_bytes(), 33u32.to_be_bytes()].as_flattened(),
            relocations: &[],
            unresolved_offset: None,
            run,
        }],
    };

    fn run(m: &mut Machine, id: u32, deadline: u64) {
        m.init_call_table(&[&[callee]], &[]);
        m.run_regions(id, deadline);
    }

    extern "C" fn callee(m: &mut Machine, entry: u32, deadline: u64, _: u32) -> u32 {
        let base = m.cpu.pc - entry * 4;
        if m.entry_check_needed && !m.verify_region_entry(base, base + 4, 1, entry) {
            m.compiled_boundary_step(deadline, 0, false);
        } else {
            m.region_abort(
                deadline,
                0,
                m.region_interval(),
                m.cpu.pc,
                (2 - entry) << 16,
                0,
            );
        }
        0
    }

    let execute = |fallback| {
        let mut m = machine();
        m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, Silent);
        m.cpu.msr = ppc::MSR_IR;
        m.map_boot_memory();
        m.install(&TABLE).unwrap();
        m.force_fallback(fallback);
        m.cpu.lr = ALIAS + 0x6000;
        for (index, address) in PHYSICAL.into_iter().enumerate() {
            m.write_physical(address, PROGRAM.as_flattened()).unwrap();
            m.cpu.pc = ALIAS + address;
            assert_eq!(m.run(2), Stop::Budget);
            assert_eq!(m.entry_check_needed, !fallback && index == 1);
            assert_eq!(m.cpu.pc, m.cpu.lr);
        }

        let state = m.save_state().unwrap();
        m.invalidate(PHYSICAL[0]).unwrap();
        assert!(!m.entry_check_needed);
        m.restore_state(&state).unwrap();
        m.refresh_limits(u64::MAX);
        assert_eq!(m.entry_check_needed, !fallback);
        for address in PHYSICAL {
            m.cpu.pc = ALIAS + address;
            assert_eq!(m.run(2), Stop::Budget);
        }
        assert_eq!(m.cpu.gpr[7], 4);
        (m.time, m.cpu.pc, m.cpu.gpr[7], m.last_exception)
    };
    assert_eq!(execute(false), execute(true));
}

#[test]
fn common_instruction_bat_layouts_keep_canonical_entry() {
    for (profile, mappings) in [
        (Profile::GameCube, &[(528, 0x8000_1fff, 2)][..]),
        (Profile::GameCube, &[(528, 0x8000_03ff, 2)][..]),
        (
            Profile::GameCube,
            &[(528, 0x8000_01ff, 2), (530, 0x8100_00ff, 0x0100_0002)][..],
        ),
        (
            Profile::Wii,
            &[(528, 0x8000_1fff, 2), (530, 0x9000_07ff, 0x1000_0002)][..],
        ),
    ] {
        let mut m = Machine::new(Config::new(profile), NullBus);
        m.cpu.msr = ppc::MSR_IR;
        for &(spr, upper, lower) in mappings {
            m.write_spr(spr, upper).unwrap();
            m.write_spr(spr + 1, lower).unwrap();
        }
        m.refresh_limits(u64::MAX);
        assert!(!m.entry_check_needed, "{profile:?} {mappings:?}");
    }
}

#[test]
fn linked_call_returns_match_fallback_in_both_directions() {
    const BASE: u32 = 0x8000_1000;
    const BLR: u32 = 0x4e80_0020;
    const PROGRAM: [[u8; 4]; 6] = [
        branch(BASE, BASE + 20, true).to_be_bytes(),
        d(14, 8, 8, 1).to_be_bytes(),
        BLR.to_be_bytes(),
        branch(BASE + 12, BASE + 8, true).to_be_bytes(),
        d(14, 8, 8, 1).to_be_bytes(),
        BLR.to_be_bytes(),
    ];
    static TABLE: RuntimeTable = RuntimeTable {
        version: alchemii_runtime::INTERFACE_VERSION,
        regions: &[Region {
            module: 0,
            section: 0,
            address: Some(BASE),
            original: PROGRAM.as_flattened(),
            entries: [
                [0, 0, 0, 32],
                [0, 0, 0, 33],
                [0, 0, 0, 34],
                [0, 0, 0, 35],
                [0, 0, 0, 36],
                [0, 0, 0, 37],
            ]
            .as_flattened(),
            relocations: &[],
            unresolved_offset: None,
            run,
        }],
    };

    fn run(m: &mut Machine, id: u32, deadline: u64) {
        m.init_call_table(&[&[section]], &[]);
        m.run_regions(id, deadline);
    }

    extern "C" fn section(m: &mut Machine, entry: u32, deadline: u64, depth: u32) -> u32 {
        if entry != 0 && entry != 3 {
            if depth != 0 && m.cpu.gpr[9] == 0 {
                // A bulk blr returns with clean limits.
                m.sync_region(1, if entry == 5 { 0 } else { 1 });
                m.cpu.pc = m.cpu.lr;
            } else {
                m.compiled_boundary_step(deadline, 0, false);
            }
            return 0;
        }
        let pc = m.cpu.pc;
        m.cpu.lr = pc + 4;
        let guard = m.call_guard();
        let interval = u32::from(m.region_interval() + 1);
        let next = if entry == 0 {
            m.call_direct_forward(deadline, 1, interval, pc, BASE + 20, 37, guard)
        } else {
            m.call_direct_backward(deadline, 1, interval, pc, BASE + 8, 34, guard)
        };
        if let Some(next) = next {
            return next;
        }
        m.compiled_boundary_step(deadline, 0, false);
        0
    }

    let execute = |fallback, entry, dirty, stop_at_return| {
        let mut m = machine();
        m.cpu.msr = ppc::MSR_IR;
        m.map_boot_memory();
        m.install(&TABLE).unwrap();
        m.write_physical(BASE & 0x1fff_ffff, PROGRAM.as_flattened())
            .unwrap();
        m.force_fallback(fallback);
        m.cpu.pc = entry;
        m.cpu.gpr[9] = u32::from(dirty);
        let stop = if stop_at_return {
            m.run_to_pc(3, entry + 4)
        } else {
            m.run(3)
        };
        assert_eq!(m.cpu.gpr[8], u32::from(!stop_at_return));
        (
            stop,
            m.time,
            m.cpu.pc,
            m.cpu.lr,
            m.cpu.gpr[8],
            m.last_exception,
        )
    };
    for entry in [BASE, BASE + 12] {
        for dirty in [false, true] {
            for stop_at_return in [false, true] {
                assert_eq!(
                    execute(false, entry, dirty, stop_at_return),
                    execute(true, entry, dirty, stop_at_return)
                );
            }
        }
    }
}

struct AsyncBus;
impl Bus for AsyncBus {
    fn read(&mut self, _: u32, _: u8) -> BusRead {
        BusRead::Unclaimed
    }
    fn write(&mut self, address: u32, _: u8, value: u32) -> BusWrite {
        match address {
            0x0c00_0000 => BusWrite::Read(ReadRequest {
                offset: value.into(),
                address: 0x2000,
                size: 4,
            }),
            0x0c00_0004 => BusWrite::Halt(value),
            _ => BusWrite::Unclaimed,
        }
    }
}

#[test]
fn cooperative_host_completes_read_without_stepping_guest() {
    let mut m = Machine::new(Config::new(Profile::GameCube), AsyncBus);
    words(
        &mut m,
        0x1000,
        &[d(36, 3, 4, 0), d(32, 3, 0, 0x2000), d(36, 3, 4, 4)],
    );
    m.cpu.pc = 0x1000;
    m.cpu.gpr[3] = 0x5000;
    m.cpu.gpr[4] = 0x0c00_0000;
    let waiting = Stop::Waiting(ReadRequest {
        offset: 0x5000,
        address: 0x2000,
        size: 4,
    });
    assert_eq!(m.run(10), waiting);
    assert_eq!(m.run(10), waiting);
    assert_eq!(m.time, 1);
    m.complete_read(Ok(&42u32.to_be_bytes())).unwrap();
    assert_eq!(m.run(10), Stop::Halted(42));
    assert_eq!(m.time, 3);
}

#[test]
fn recursive_guest_uses_only_guest_stack() {
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let mut m = Machine::new(Config::new(Profile::GameCube), AsyncBus);
            m.cpu.pc = 0x1000;
            m.cpu.gpr[1] = 0x0010_0000;
            m.cpu.gpr[3] = 100_000;
            m.cpu.gpr[4] = 0x0c00_0000;
            words(
                &mut m,
                0x1000,
                &[branch(0x1000, 0x1100, true), d(36, 3, 4, 4)],
            );
            for (entry, other) in [(0x1100, 0x1140), (0x1140, 0x1100)] {
                words(
                    &mut m,
                    entry,
                    &[
                        d(14, 3, 3, -1),
                        d(11, 0, 3, 0),
                        0x4d82_0020, // cmpwi, beqlr
                        mfspr(0, 8),
                        d(37, 0, 1, -4),
                        branch(entry + 20, other, true),
                        d(32, 0, 1, 0),
                        d(14, 1, 1, 4),
                        mtspr(0, 8),
                        0x4e80_0020,
                    ],
                );
            }
            assert_eq!(m.run(1_100_000), Stop::Halted(0));
            assert_eq!(m.cpu.gpr[1], 0x0010_0000);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn branch_into_a_translated_region_and_return_to_fallback() {
    let mut m = Machine::new(Config::new(Profile::GameCube), AsyncBus);
    m.install(&CODE).unwrap();
    words(&mut m, 0x1000, &[d(14, 3, 0, 17), 0x4e80_0020]);
    // bctr targets the second instruction, which returns to a wholly unknown region.
    words(&mut m, 0x2000, &[0x4e80_0420]);
    words(&mut m, 0x3000, &[d(36, 3, 4, 4)]);
    m.cpu.pc = 0x2000;
    m.cpu.ctr = 0x1004;
    m.cpu.lr = 0x3000;
    m.cpu.gpr[3] = 42;
    m.cpu.gpr[4] = 0x0c00_0000;
    assert_eq!(m.run(10), Stop::Halted(42));
    assert_eq!(m.translated, 1);
    assert_eq!(m.fallback, 2);
}

#[test]
fn cross_region_call_boundaries_match_fallback() {
    use alchemii_runtime::{
        HardwareConfig, Host,
        hw::{AI, PI},
    };

    struct Silent;
    impl Host for Silent {}

    const CALLER: u32 = 0x8000_1000;
    const CALLEE: u32 = 0x8002_1000;
    const CALLER_PROGRAM: [[u8; 4]; 3] = [
        branch(CALLER, CALLEE, true).to_be_bytes(),
        d(14, 8, 8, 1).to_be_bytes(),
        0x4800_0000u32.to_be_bytes(),
    ];
    const CALLEE_PROGRAM: [[u8; 4]; 5] = [
        d(47, 30, 5, 0).to_be_bytes(), // stmw in RAM
        d(36, 6, 4, 0).to_be_bytes(),  // Start the AI timer
        d(32, 7, 4, 0).to_be_bytes(),  // Read AI control
        0x7d20_0124u32.to_be_bytes(),  // mtmsr r9
        0x4e80_0020u32.to_be_bytes(),  // blr
    ];

    fn run(m: &mut Machine, id: u32, deadline: u64) {
        m.init_call_table(&[&[caller, callee]], &[]);
        m.run_regions(id, deadline);
    }

    extern "C" fn caller(m: &mut Machine, entry: u32, deadline: u64, depth: u32) -> u32 {
        assert_eq!(depth, 0);
        if m.entry_check_needed && !m.verify_region_entry(CALLER, CALLER + 8, 1, entry) {
            m.compiled_boundary_step(deadline, 0, false);
            return 0;
        }
        if entry == 0 {
            let guard = m.call_guard();
            let interval = m.region_interval() + 1;
            m.cpu.lr = CALLER + 4;
            let next = m.call_direct(deadline, 1, u32::from(interval), CALLER, CALLEE, 64, guard);
            if m.cpu.gpr[10] == 0 && m.call_guard() == guard {
                assert_eq!(next, None);
            } else {
                assert_eq!(next, Some(0));
            }
            if let Some(next) = next {
                return next;
            }
        }
        let pc = m.cpu.pc;
        let count = (CALLER + 12 - pc) / 4;
        m.region_abort(deadline, 0, m.region_interval(), pc, count << 16, depth)
    }

    extern "C" fn callee(m: &mut Machine, entry: u32, deadline: u64, depth: u32) -> u32 {
        if m.entry_check_needed && !m.verify_region_entry(CALLEE, CALLEE + 16, 2, entry) {
            m.compiled_boundary_step(deadline, 0, false);
            return 0;
        }
        let pc = m.cpu.pc;
        let count = (CALLEE + 20 - pc) / 4;
        m.region_abort(deadline, 0, m.region_interval(), pc, count << 16, depth)
    }

    static TABLE: RuntimeTable = RuntimeTable {
        version: alchemii_runtime::INTERFACE_VERSION,
        regions: &[
            Region {
                module: 0,
                section: 0,
                address: Some(CALLER),
                original: CALLER_PROGRAM.as_flattened(),
                entries: [[0, 0, 0, 32], [0, 0, 0, 33], [0, 0, 0, 34]].as_flattened(),
                relocations: &[],
                unresolved_offset: None,
                run,
            },
            Region {
                module: 0,
                section: 1,
                address: Some(CALLEE),
                original: CALLEE_PROGRAM.as_flattened(),
                entries: [
                    [0, 0, 0, 64],
                    [0, 0, 0, 65],
                    [0, 0, 0, 66],
                    [0, 0, 0, 67],
                    [0, 0, 0, 68],
                ]
                .as_flattened(),
                relocations: &[],
                unresolved_offset: None,
                run,
            },
        ],
    };

    let execute = |fallback, invalidate, change_msr, flash| {
        let mut config = Config::new(Profile::GameCube);
        config.core_hz = 32_000;
        config.bus_hz = 8_000;
        let mut m = Machine::new(config, NullBus);
        m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, Silent);
        m.install(&TABLE).unwrap();
        m.force_fallback(fallback);
        m.write_physical(CALLER & 0x7fff_ffff, CALLER_PROGRAM.as_flattened())
            .unwrap();
        m.write_physical(CALLEE & 0x7fff_ffff, CALLEE_PROGRAM.as_flattened())
            .unwrap();
        for (address, value) in [(PI + 4, 1 << 5), (AI + 12, 6)] {
            m.store(Store {
                access: Access { address, width: 4 },
                value,
            })
            .unwrap();
        }
        m.map_boot_memory();
        m.write_spr(540, 0xcc00_0003).unwrap();
        m.write_spr(541, 0x0c00_002a).unwrap();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_EE;
        m.cpu.gpr[4] = AI | 0xc000_0000;
        m.cpu.gpr[5] = 0x8000_4000;
        m.cpu.gpr[6] = 5; // Enable the 32 kHz counter and its interrupt.
        m.cpu.gpr[9] = m.cpu.msr | if change_msr { ppc::MSR_PR } else { 0 };
        m.cpu.gpr[30..32].copy_from_slice(&[0x0102_0304, 0x0506_0708]);

        m.cpu.pc = CALLEE;
        assert_eq!(m.run(1), Stop::Budget);
        if flash {
            m.write_spr(1008, 0x800).unwrap();
            assert!(!m.entry_check_needed);
            assert_eq!(m.dispatch_next_id(CALLEE), 0);
            m.cpu.pc = CALLEE;
            assert_eq!(m.run(1), Stop::Budget);
            assert!(!m.entry_check_needed);
        }
        assert_eq!(m.dispatch_next_id(CALLEE), if fallback { 0 } else { 64 });
        if invalidate {
            words(&mut m, CALLEE & 0x7fff_ffff, &[d(14, 10, 0, 42)]);
            let old_guard = m.call_guard();
            m.cpu.gpr[11] = CALLEE;
            op(&mut m, x(0, 0, 11, 982, false)).unwrap(); // icbi
            assert_ne!(m.call_guard(), old_guard);
            assert_eq!(m.dispatch_next_id(CALLEE), 0);
            assert!(!m.entry_check_needed);
            if !fallback {
                assert!(!std::ptr::fn_addr_eq(
                    m.call_table[1],
                    callee as alchemii_runtime::RegionFn
                ));
            }
        }

        m.cpu.pc = CALLER;
        assert_eq!(m.run(8), Stop::Budget);
        assert_eq!(m.cpu.gpr[8], 1);
        assert_eq!(m.cpu.gpr[10], if invalidate { 42 } else { 0 });
        assert_eq!(m.cpu.gpr[7], 5);
        let irq = m.last_exception.unwrap();
        assert_eq!(
            (irq.kind, irq.time, irq.srr0),
            (Fault::External, 9 + u64::from(flash), CALLER + 8)
        );
        assert_eq!(irq.srr1 & ppc::MSR_PR != 0, change_msr);
        assert_eq!(m.ram(0x4000, 8).unwrap(), &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(m.translated == 0, fallback);

        let state = m.save_state().unwrap();
        let len = u32::from_be_bytes(state[8..12].try_into().unwrap()) as usize;
        let mut metadata: serde_json::Value = serde_json::from_slice(&state[12..12 + len]).unwrap();
        for field in ["code", "translated", "fallback", "force_fallback"] {
            metadata.as_object_mut().unwrap().remove(field);
        }
        metadata
    };

    for (invalidate, change_msr, flash) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (true, false, true),
    ] {
        assert_eq!(
            execute(false, invalidate, change_msr, flash),
            execute(true, invalidate, change_msr, flash),
            "invalidate={invalidate}, change_msr={change_msr}, flash={flash}"
        );
    }
}

#[test]
fn relocated_entry_reports_the_original_faulting_instruction_fields() {
    // The loader patched the lower half of lfd r3,0(r4) to the offset 1.
    static TABLE: RuntimeTable = RuntimeTable {
        version: alchemii_runtime::INTERFACE_VERSION,
        regions: &[Region {
            module: 2,
            section: 1,
            address: None,
            original: &[0xc8, 0x64, 0, 0],
            entries: &[0, 0, 0, 1],
            relocations: &[Relocation {
                offset: 2,
                kind: 4,
                target_module: 0,
                target_section: 0,
                addend: 1,
            }],
            unresolved_offset: None,
            run: test_entry,
        }],
    };
    let mut results = Vec::new();
    for translated in [false, true] {
        let mut m = machine();
        if translated {
            m.install(&TABLE).unwrap();
        }
        m.cpu.pc = 0x1000;
        m.cpu.gpr[4] = 0x3000;
        m.cpu.msr = ppc::MSR_FP;
        words(&mut m, 0x1000, &[d(50, 3, 4, 1)]);
        assert_eq!(m.run(1), Stop::Budget);
        assert_eq!(m.cpu.pc, 0x600);
        assert_eq!(m.cpu.spr[19], 0x3001);
        assert_eq!(m.translated, u64::from(translated));
        results.push((m.cpu.spr[18], m.last_exception));
    }
    assert_eq!(results[0], results[1]);
}

/// The field of a relocated branch holds the lower bits of its distance alone. Where they do
/// not reach the target, the CPU goes elsewhere than the relocation says.
#[test]
fn a_section_with_a_branch_out_of_reach_does_not_bind() {
    for (addend, bound) in [(0x0200_0ffcu32, true), (0x0200_1000, false)] {
        let table: &'static RuntimeTable = Box::leak(Box::new(RuntimeTable {
            version: alchemii_runtime::INTERFACE_VERSION,
            regions: Box::leak(Box::new([Region {
                module: 2,
                section: 1,
                address: None,
                original: &[0x48, 0, 0, 1],
                entries: &[0, 0, 0, 1],
                relocations: Box::leak(Box::new([Relocation {
                    offset: 0,
                    kind: 10,
                    target_module: 0,
                    target_section: 0,
                    addend,
                }])),
                unresolved_offset: None,
                run: test_entry,
            }])),
        }));
        let mut m = machine();
        m.install(table).unwrap();
        m.cpu.pc = 0x1000;
        let field = addend.wrapping_sub(0x1000) & 0x03ff_fffc;
        words(&mut m, 0x1000, &[0x4800_0001 | field]);
        assert_eq!(m.run(1), Stop::Budget);
        assert_eq!(m.cpu.pc == addend, bound, "{addend:x}");
        assert_eq!(m.translated, u64::from(bound), "{addend:x}");
    }
}

#[test]
fn broadway_quantized_load_with_boot_hid4_and_pse_alone() {
    let mut m = Machine::new(Config::new(Profile::Wii), NullBus);
    m.cpu.msr = ppc::MSR_FP;
    assert_eq!(m.read_spr(1011).unwrap(), 0x8000_0000);
    m.write_spr(912, 0x0106_0000).unwrap(); // Signed bytes scaled by 2^-1
    m.write_physical(0x2000, &[0xfc, 8]).unwrap();
    m.cpu.gpr[4] = 0x2000;
    let load = d(56, 3, 4, 0);
    assert_eq!(op(&mut m, load), Err(ppc::ILLEGAL.into()));
    m.write_spr(920, ppc::HID2_PSE).unwrap();
    op(&mut m, load).unwrap();
    assert_eq!(m.cpu.fpr[3], [(-2f64).to_bits(), 4f64.to_bits()]);
    assert_eq!(m.read_spr(1011).unwrap(), 0x8000_0000);
    m.write_spr(1011, 0x0108_0000).unwrap(); // PS1_CTL + PS2_CTL
    assert_eq!(m.read_spr(1011).unwrap(), 0x8108_0000);
    m.write_spr(920, 0).unwrap();
    assert_eq!(op(&mut m, load), Err(ppc::ILLEGAL.into()));
}

#[test]
fn broadway_has_secondary_bats() {
    let mut m = Machine::new(Config::new(Profile::Wii), NullBus);
    m.cpu.msr = ppc::MSR_FP;
    m.write_spr(920, ppc::HID2_PSE).unwrap();
    let paired = f(4, 3, 4, 5, 0, 21, false);
    m.write_spr(1011, 0x0200_0000).unwrap(); // SBE
    assert_eq!(m.read_spr(1011).unwrap(), 0x8200_0000);
    m.cpu.fpr[4] = [2f64.to_bits(), 3f64.to_bits()];
    m.cpu.fpr[5] = [4f64.to_bits(), 5f64.to_bits()];
    op(&mut m, paired).unwrap();
    assert_eq!(m.cpu.fpr[3], [6f64.to_bits(), 8f64.to_bits()]);
    m.write_spr(568, 0x7000_0002).unwrap(); // DBAT4: supervisor, 128 KiB
    m.write_spr(569, 0x1000_0002).unwrap();
    m.cpu.msr |= ppc::MSR_DR;
    m.cpu.gpr[4] = 0x7000_0300;
    m.cpu.gpr[3] = 0x0123_4567;
    op(&mut m, d(36, 3, 4, 0)).unwrap();
    assert_eq!(
        m.ram(0x1000_0300, 4).unwrap(),
        &0x0123_4567u32.to_be_bytes()
    );
    let mut gekko = machine();
    assert_eq!(gekko.read_spr(568), Err(ppc::ILLEGAL.into()));
    gekko.cpu.msr = ppc::MSR_PR;
    assert_eq!(gekko.read_spr(287), Err(ppc::PRIVILEGED.into()));
    assert_eq!(gekko.write_spr(8, 0x4321), Ok(()));
    assert_eq!(gekko.read_spr(8).unwrap(), 0x4321);
}

#[test]
fn unaligned_ram_transfer_crosses_bats_without_partial_commit() {
    let mut m = machine();
    m.cpu.msr = ppc::MSR_DR;
    m.write_spr(536, 0x6000_0002).unwrap();
    m.write_spr(537, 0x0000_0002).unwrap();
    m.write_spr(538, 0x6002_0002).unwrap();
    m.write_spr(539, 0x0008_0002).unwrap();
    let access = Access {
        address: 0x6001_fffe,
        width: 4,
    };
    m.store(Store {
        access,
        value: 0xaabb_ccdd,
    })
    .unwrap();
    assert_eq!(m.ram(0x1fffe, 2).unwrap(), &[0xaa, 0xbb]);
    assert_eq!(m.ram(0x80000, 2).unwrap(), &[0xcc, 0xdd]);
    assert_eq!(m.load(access).unwrap(), 0xaabb_ccdd);
    // Mark the second physical block read-only; a store must leave both alone.
    m.write_spr(539, 0x0008_0001).unwrap();
    assert_eq!(
        m.store(Store { access, value: 0 }),
        Err(Fault::Storage {
            address: access.address,
            cause: 0x0a00_0000,
            instruction: false,
        }
        .into())
    );
    assert_eq!(m.load(access).unwrap(), 0xaabb_ccdd);
}

#[test]
fn complete_instruction_aliases_preserve_region_offsets() {
    let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
    m.cpu.msr = ppc::MSR_IR;
    m.map_boot_memory();
    assert!(!m.entry_check_needed);

    // The first BAT maps only the first 16 MiB of the new MEM1 alias.
    m.cpu.spr[530..532].copy_from_slice(&[0xc000_01ff, 0x0000_0002]);
    assert_eq!(m.run(0), Stop::Budget);
    assert!(m.entry_check_needed);

    // A contiguous 8 MiB BAT completes the alias without changing the original mapping.
    m.cpu.spr[532..534].copy_from_slice(&[0xc100_00ff, 0x0100_0002]);
    assert_eq!(m.run(0), Stop::Budget);
    assert!(!m.entry_check_needed);
}

#[test]
fn sdk_mem2_mapping_keeps_the_mem2_fast_paths() {
    // The Wii SDK maps MEM2 in 32, 16 and 4 MiB blocks up to 0x933f_ffff, cached and
    // uncached, and leaves the top 12 MiB (IOS) unmapped.
    let mut m = Machine::new(Config::new(Profile::Wii), NullBus);
    m.map_boot_memory();
    for (pair, upper, lower) in [
        (2, 0x9000_03ff, 0x1000_0002),
        (3, 0xd000_03ff, 0x1000_002a),
        (4, 0x9200_01ff, 0x1200_0002),
        (5, 0xd200_01ff, 0x1200_002a),
        (6, 0x9300_007f, 0x1300_0002),
        (7, 0xd300_007f, 0x1300_002a),
    ] {
        let spr = if pair < 4 {
            536 + pair * 2
        } else {
            568 + (pair - 4) * 2
        };
        m.write_spr(spr, upper).unwrap();
        m.write_spr(spr + 1, lower).unwrap();
    }
    m.cpu.msr |= ppc::MSR_DR;
    m.write_physical(0x133f_fffc, &[1, 2, 3, 4]).unwrap();
    m.refresh_limits(u64::MAX);
    let mask = m.region_mem_mask();
    assert_eq!(mask & 0xf, 0xf, "MEM1 and MEM2 read and write fast paths");
    assert_eq!(m.fast_load_wii::<4>(mask, 0x933f_fffc), Some(0x0102_0304));
    assert_eq!(m.fast_load_wii::<4>(mask, 0xd33f_fffc), Some(0x0102_0304));
    // The unmapped IOS area stays on the exact path, which raises the DSI.
    assert_eq!(m.fast_load_wii::<4>(mask, 0x933f_fffe), None);
    assert_eq!(m.fast_load_wii::<4>(mask, 0x9340_0000), None);
}

#[test]
fn direct_boot_bat_pairs_match_each_processor_profile() {
    for profile in [Profile::GameCube, Profile::Wii] {
        let mut m = Machine::new(Config::new(profile), NullBus);
        m.cpu.spr[528..544].fill(u32::MAX);
        m.map_boot_memory();
        assert_eq!(
            &m.cpu.spr[528..544],
            &[
                0x8000_1fff,
                2,
                0,
                0,
                0,
                0,
                0,
                0,
                0x8000_1fff,
                2,
                0xc000_1fff,
                0x2a,
                0,
                0,
                0,
                0
            ]
        );
        if profile == Profile::Wii {
            assert_eq!(m.cpu.spr[1011], 0x8200_0000);
            assert_eq!(
                &m.cpu.spr[560..576],
                &[
                    0x9000_1fff,
                    0x1000_0002,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0x9000_1fff,
                    0x1000_0002,
                    0xd000_1fff,
                    0x1000_002a,
                    0,
                    0,
                    0,
                    0
                ]
            );
        }
    }
}

const FIFO_PROGRAM: [u32; 25] = {
    [
        d(36, 5, 4, 0), // Draw followed by padding.
        d(36, 0, 4, 0),
        d(36, 0, 4, 0),
        d(36, 0, 4, 0),
        d(60, 0, 4, 0),      // Raw paired-single.
        d(60, 0, 4, 0x1000), // Two quantized bytes.
        d(44, 0, 4, 0),
        d(61, 0, 4, 0x2004), // Two quantized halfwords, with base update.
        d(36, 6, 4, 0),      // BP token and finish.
        d(36, 7, 4, 0),
        d(36, 8, 4, 0),
        d(36, 0, 4, 0),
        d(36, 0, 4, 0),
        d(36, 0, 4, 0),
        d(36, 0, 4, 0),
        d(60, 0, 4, 0), // First lane completes the burst.
        0x4800_0000,
        d(36, 0, 4, 0), // CP stops reading at the breakpoint.
        d(36, 0, 4, 0),
        d(36, 0, 4, 0),
        d(36, 0, 4, 0),
        d(36, 0, 4, 0),
        d(36, 0, 4, 0),
        d(60, 0, 4, 0x2000), // Completes the burst and asserts the watermark.
        0x4800_0000,
    ]
};

fn run_fifo_stream(m: &mut Machine, _: u32, deadline: u64) {
    use alchemii_runtime::RegionStore;

    let pc = m.cpu.pc;
    let start = ((pc - 0x1000) / 4) as usize;
    let end = match start {
        0 => 16,
        17 => 24,
        _ => unreachable!(),
    };
    let count = (end - start) as u32;
    let cost = u64::from(m.config().cycles_per_instruction);
    let next_time = m.time + u64::from(count) * cost;
    let interval = m.region_interval();
    if next_time >= m.fast_limit
        || (u32::from(interval) + count >= 2048 && next_time >= m.back_limit)
    {
        m.region_abort(deadline, 0, interval, pc, count << 16, 0);
        return;
    }
    let mut address = m.cpu.gpr[4];
    for (i, &word) in FIFO_PROGRAM[start..end].iter().enumerate() {
        let time = m.time + i as u64 * cost;
        let result = match word >> 26 {
            36 => {
                let value = u64::from(m.cpu.gpr[(word >> 21 & 31) as usize]);
                m.fast_store::<4>(m.region_mem_mask(), address, value, time)
            }
            44 => m.fast_store::<2>(m.region_mem_mask(), address, 0, time),
            60 | 61 => {
                let ea = address + (word & 0xfff);
                let result = m.region_psq_store(ea, 0, (word >> 12 & 7) as u8, false, time);
                if word >> 26 == 61 {
                    address = ea;
                }
                result
            }
            _ => unreachable!(),
        };
        if matches!(start + i, 15 | 23) {
            assert_eq!(result, RegionStore::FifoExit);
            m.cpu.gpr[4] = address;
            m.region_fifo_exit(deadline, i as u32, interval + i as u16, pc + i as u32 * 4);
            return;
        }
        assert_eq!(result, RegionStore::Continue);
    }
    m.cpu.gpr[4] = address;
    m.cpu.pc = pc + count * 4;
    m.sync_region(count, interval + count as u16);
}

#[test]
fn compiled_fifo_stream_matches_fallback_across_bursts_and_interrupts() {
    use alchemii_runtime::{
        HardwareConfig, Host,
        hw::{CP, FIFO, PE, PI},
    };
    struct Silent;
    impl Host for Silent {}

    static TABLE: RuntimeTable = RuntimeTable {
        version: alchemii_runtime::INTERFACE_VERSION,
        regions: &[Region {
            module: 0,
            section: 0,
            address: Some(0x1000),
            original: &{
                let mut bytes = [0; 100];
                let mut i = 0;
                while i < FIFO_PROGRAM.len() {
                    let word = FIFO_PROGRAM[i].to_be_bytes();
                    bytes[4 * i] = word[0];
                    bytes[4 * i + 1] = word[1];
                    bytes[4 * i + 2] = word[2];
                    bytes[4 * i + 3] = word[3];
                    i += 1;
                }
                bytes
            },
            entries: &{
                let mut entries = [0; 100];
                entries[3] = 1;
                entries[71] = 2;
                entries
            },
            relocations: &[],
            unresolved_offset: None,
            run: run_fifo_stream,
        }],
    };

    let run = |fallback| {
        let mut config = Config::new(Profile::GameCube);
        config.cycles_per_instruction = 4;
        let mut m = Machine::new(config, NullBus);
        m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, Silent);
        m.install(&TABLE).unwrap();
        m.force_fallback(fallback);
        words(&mut m, 0x1000, &FIFO_PROGRAM);
        let put = |m: &mut Machine, address, width, value| {
            m.store(Store {
                access: Access { address, width },
                value,
            })
            .unwrap();
        };
        for (offset, value) in [(4, 0x800), (12, 0x8000), (16, 0x8060), (20, 0x8000)] {
            put(&mut m, PI + offset, 4, value);
        }
        for (offset, value) in [
            (0x20, 0x8000u32),
            (0x24, 0x8060),
            (0x34, 0x8000),
            (0x38, 0x8000),
            (0x3c, 0x8040),
        ] {
            put(&mut m, CP + offset, 4, u64::from(value.rotate_left(16)));
        }
        put(&mut m, CP + 2, 2, 0x17);
        put(&mut m, PE + 0xa, 2, 3);
        m.map_boot_memory();
        m.write_spr(540, 0xcc00_0002).unwrap();
        m.write_spr(541, 0x0c00_002a).unwrap();
        m.write_spr(920, ppc::HID2_PSE).unwrap();
        m.write_spr(913, 4).unwrap();
        m.write_spr(914, 5).unwrap();
        m.cpu.msr = ppc::MSR_DR | ppc::MSR_FP;
        m.cpu.pc = 0x1000;
        m.cpu.gpr[4] = FIFO | 0xc000_0000;
        m.cpu.gpr[5..9].copy_from_slice(&[0xb800_0300, 0x6148_00ca, 0xfe61_4500, 0x0002_0000]);
        let get = |m: &mut Machine, address, width| {
            m.load(Access {
                address: address | 0xc000_0000,
                width,
            })
            .unwrap()
        };
        assert_eq!(m.run(72), Stop::Budget);
        assert_eq!(m.time, 72);
        assert_eq!(get(&mut m, PE + 0xa, 2), 3);
        assert_eq!(get(&mut m, PE + 0xe, 2), 0);
        assert_eq!(m.fifo_bytes(), 68);
        assert_eq!(m.cpu.pc, 0x1040);
        assert_eq!(m.cpu.gpr[4], 0xcc00_8004);
        assert_eq!(m.run(4), Stop::Budget);
        // Both are pending, which only the causes show.
        assert_eq!(get(&mut m, PE + 0xa, 2), 3);
        assert_eq!(get(&mut m, PI, 4) & 0x600, 0x600);
        assert_eq!(get(&mut m, PE + 0xe, 2), 0xcafe);

        m.reserve(0xc000_8040).unwrap();
        m.cpu.pc = 0x1044;
        m.cpu.msr |= ppc::MSR_EE;
        assert_eq!(m.run(32), Stop::Budget);
        assert_eq!(m.time, 108);
        let irq = m.last_exception.unwrap();
        assert_eq!(
            (irq.kind, irq.time, irq.srr0),
            (Fault::External, 108, 0x1060)
        );
        m.cpu.msr |= ppc::MSR_DR;
        assert_eq!(get(&mut m, PI, 4) & 0xe00, 0xe00);
        assert_eq!(get(&mut m, CP + 0x30, 4), 0x0020_0000);
        assert_eq!(m.fifo_bytes(), 96);
        assert_eq!(m.translated, if fallback { 0 } else { 23 });
        assert!(
            !m.conditional_store(Store {
                access: Access {
                    address: 0xc000_8040,
                    width: 4
                },
                value: 0,
            })
            .unwrap()
        );
        (m.ram(0x8000, 96).unwrap().to_vec(), irq)
    };

    assert_eq!(run(false), run(true));
}

/// Play v2 code appends a gather-port store that leaves the block short in place, and calls
/// the runtime for everything else. Replay one store sequence that way and through the
/// runtime alone, and require identical machine state after every store.
#[cfg(feature = "play-layout")]
#[test]
fn inline_gather_appends_match_the_runtime_port_path() {
    use alchemii_runtime::{
        HardwareConfig, Host, RegionStore,
        hw::{FIFO, PI},
        region_abi::play_inline_gather_store,
    };
    struct Silent;
    impl Host for Silent {}

    fn put(m: &mut Machine, address: u32, width: u8, value: u64) {
        m.store(Store {
            access: Access { address, width },
            value,
        })
        .unwrap();
    }
    // Map the port through DBAT2 and let a zero-budget run rebuild the data tables.
    fn map_port(m: &mut Machine) {
        m.write_spr(540, 0xcc00_0002).unwrap();
        m.write_spr(541, 0x0c00_002a).unwrap();
        m.cpu.msr = ppc::MSR_DR;
        assert_eq!(m.run(0), Stop::Budget);
    }
    fn machine() -> Machine {
        let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
        m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, Silent);
        for (offset, value) in [(12, 0x8000), (16, 0x80e0), (20, 0x8000)] {
            put(&mut m, PI + offset, 4, value);
        }
        m.map_boot_memory();
        map_port(&mut m);
        m
    }
    const PORT: u32 = FIFO | 0xc000_0000;
    // One store: in place when allowed (true), else the runtime path as the slow call.
    fn store(
        m: &mut Machine,
        inline: bool,
        width: u32,
        value: u64,
        time: u64,
    ) -> Option<RegionStore> {
        if inline && play_inline_gather_store(m, PORT, value, width) {
            return None;
        }
        let mask = m.region_mem_mask();
        Some(match width {
            1 => m.fast_store::<1>(mask, PORT, value, time),
            2 => m.fast_store::<2>(mask, PORT, value, time),
            4 => m.fast_store::<4>(mask, PORT, value, time),
            _ => m.fast_store::<8>(mask, PORT, value, time),
        })
    }

    let (mut fast, mut reference) = (machine(), machine());
    let mut time = 0;
    let mut value = 0x0102_0304_0506_0708u64;
    // Run `widths` on both machines and return which stores went in place. Saving a state
    // turns the path off (it may roll back DSP state), so compare states only with `same`.
    let mut run = |fast: &mut Machine, reference: &mut Machine, widths: &[u32]| {
        let mut placed = Vec::new();
        for &width in widths {
            time += 4;
            value = value.rotate_left(13) ^ 0x9e37_79b9_7f4a_7c15;
            let got = store(fast, true, width, value, time);
            let want = store(reference, false, width, value, time);
            if let Some(result) = got {
                assert_eq!(result, want.unwrap(), "width {width} at {time}");
            }
            placed.push(got.is_none());
            assert_eq!(fast.fifo_bytes(), reference.fifo_bytes());
            assert_eq!(fast.ram(0x8000, 0xe0), reference.ram(0x8000, 0xe0));
        }
        placed
    };
    let same = |fast: &mut Machine, reference: &mut Machine| {
        assert!(fast.save_state().unwrap() == reference.save_state().unwrap());
    };
    const F: bool = false;
    const T: bool = true;

    // The first store arms the path; each width then appends in place while the block
    // stays short, and the store that reaches exactly 32 bytes bursts through the runtime.
    assert_eq!(
        run(&mut fast, &mut reference, &[4, 1, 2, 4, 8, 4, 2, 1, 2, 4]),
        [F, T, T, T, T, T, T, T, T, F]
    );
    // The path stays armed after a burst. At 30 pending bytes a 4-byte store would
    // overflow the block, so it bursts out of line and leaves two bytes pending.
    assert_eq!(
        run(&mut fast, &mut reference, &[8, 8, 8, 4, 2, 4, 2]),
        [T, T, T, T, T, F, T]
    );
    same(&mut fast, &mut reference);

    // Each change to what the runtime checks turns the path off until a runtime store.
    for change in 0..5 {
        // Armed again before the change.
        assert_eq!(run(&mut fast, &mut reference, &[2, 1]), [F, T]);
        let after: &[bool] = match change {
            0 => {
                // Unmap the port: stores no longer reach it at all, then map it again.
                for m in [&mut fast, &mut reference] {
                    m.write_spr(540, 0).unwrap();
                    m.write_spr(541, 0).unwrap();
                    assert_eq!(m.run(0), Stop::Budget);
                }
                assert_eq!(run(&mut fast, &mut reference, &[4]), [F]);
                for m in [&mut fast, &mut reference] {
                    map_port(m);
                }
                &[F, T, T]
            }
            1 => {
                // A write to the PI write pointer keeps the pending bytes.
                for m in [&mut fast, &mut reference] {
                    put(m, (PI + 20) | 0xc000_0000, 4, 0x8040);
                }
                &[F]
            }
            2 => {
                // A write to WPAR discards them; the data tables are rebuilt by the next run.
                for m in [&mut fast, &mut reference] {
                    m.write_spr(921, 0x0c00_8000).unwrap();
                    assert_eq!(m.run(0), Stop::Budget);
                }
                &[F, T, T]
            }
            3 => {
                // While any reservation is held, port stores go through the runtime.
                for m in [&mut fast, &mut reference] {
                    m.reserve(0xc000_8000).unwrap();
                }
                assert_eq!(run(&mut fast, &mut reference, &[2, 4, 4]), [F, F, F]);
                for m in [&mut fast, &mut reference] {
                    let store = Store {
                        access: Access {
                            address: 0xc000_8000,
                            width: 4,
                        },
                        value: 0,
                    };
                    assert!(m.conditional_store(store).unwrap());
                }
                &[F, T]
            }
            _ => {
                // A snapshot with pending bytes restores into a fresh machine; restore the
                // reference too, so both resume from the same restored conditions.
                for m in [&mut fast, &mut reference] {
                    let state = m.save_state().unwrap();
                    *m = machine();
                    m.restore_state(&state).unwrap();
                    // The restored pending bytes continue through the interpreter's port
                    // store, which also rebuilds the schedule a restore leaves dirty.
                    assert_eq!(m.run(0), Stop::Budget);
                    put(m, PORT, 1, 0x5a);
                }
                &[F, T, T]
            }
        };
        let placed = run(&mut fast, &mut reference, &[2, 4, 4]);
        assert_eq!(&placed[..after.len()], after, "change {change}");
        assert!(
            !run(&mut fast, &mut reference, &[8; 8])
                .iter()
                .all(|&placed| placed),
            "a block completes within 64 bytes"
        );
        same(&mut fast, &mut reference);
    }
}

#[test]
fn partial_fifo_burst_keeps_legacy_snapshot_bytes() {
    use alchemii_runtime::{
        HardwareConfig, Host,
        hw::{FIFO, PI},
    };
    struct Silent;
    impl Host for Silent {}

    fn machine() -> Machine {
        let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
        m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, Silent);
        m
    }
    fn put(m: &mut Machine, address: u32, width: u8, value: u64) {
        m.store(Store {
            access: Access { address, width },
            value,
        })
        .unwrap();
    }
    let mut original = machine();
    for (offset, value) in [(12, 0x8000), (16, 0x8060), (20, 0x8000)] {
        put(&mut original, PI + offset, 4, value);
    }
    for start in [0, 8, 16] {
        put(
            &mut original,
            FIFO,
            8,
            u64::from_be_bytes(std::array::from_fn(|i| start + i as u8)),
        );
    }
    put(&mut original, FIFO, 4, 0x1819_1a1b);
    put(&mut original, FIFO, 2, 0x1c1d);
    let state = original.save_state().unwrap();
    let metadata_len = u32::from_be_bytes(state[8..12].try_into().unwrap()) as usize;
    let metadata: serde_json::Value =
        serde_json::from_slice(&state[12..12 + metadata_len]).unwrap();
    assert_eq!(
        metadata["hardware"]["graphics"]["gather"],
        serde_json::json!((0..30).collect::<Vec<_>>())
    );
    assert_eq!(
        metadata["hardware"]["graphics"]["ram_gather"],
        serde_json::json!([])
    );

    let mut restored = machine();
    restored.restore_state(&state).unwrap();
    assert!(restored.save_state().unwrap() == state);
    for m in [&mut original, &mut restored] {
        // Consume two bytes of the next store, then retain the two-byte remainder.
        put(m, FIFO, 4, 0x1e1f_2021);
        assert_eq!(m.ram(0x8000, 32).unwrap(), &(0..32).collect::<Vec<_>>());
        for start in [34, 42, 50] {
            put(
                m,
                FIFO,
                8,
                u64::from_be_bytes(std::array::from_fn(|i| start + i as u8)),
            );
        }
        put(m, FIFO, 4, 0x3a3b_3c3d);
        put(m, FIFO, 2, 0x3e3f);
        assert_eq!(m.ram(0x8020, 32).unwrap(), &(32..64).collect::<Vec<_>>());
        assert_eq!(m.fifo_bytes(), 64);
    }
}

#[test]
fn compiled_cache_probe_matches_reference_faults() {
    for (msr, address) in [
        (ppc::MSR_DR, 0x8000_0044),
        (ppc::MSR_DR, 0x9000_0044),
        (ppc::MSR_DR | ppc::MSR_PR, 0x8000_0044),
        (ppc::MSR_DR, 0xa000_0044),
        (ppc::MSR_ME, 0x9000_0044),
        (0, 0x9000_0044),
    ] {
        let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
        m.map_boot_memory();
        // A supervisor-only BAT window with access protection.
        m.write_spr(538, 0xa000_0002).unwrap();
        m.write_spr(539, 0).unwrap();
        m.cpu.msr = msr;
        m.refresh_limits(u64::MAX);
        let expected = ppc::evaluate(
            &mut m,
            &ppc::Op::Cache {
                kind: ppc::Cache::Probe,
                address: ppc::Address {
                    base: None,
                    offset: ppc::Value::Imm(address),
                },
            },
        );
        assert_eq!(m.compiled_cache_probe(address), expected);
    }
}

#[test]
fn exact_mmio_polls_match_fallback_while_dsp_waits_and_replies() {
    use alchemii_runtime::{
        HardwareConfig, Host,
        hw::{DSP, PI, VI},
    };

    struct Silent;
    impl Host for Silent {}

    const PC: u32 = 0x8000_4000;
    const MMIO: u32 = 0xcc00_0000;
    thread_local! {
        static DEVICE_EXITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    const POLLS: [(u16, u8); 8] = [
        (0x5000, 2),
        (0x5002, 2),
        (0x5004, 2),
        (0x500a, 2),
        (0x3000, 4),
        (0x3004, 4),
        (0x202c, 4),
        (0x0000, 2),
    ];
    const fn poll_program() -> [[u8; 4]; 9] {
        let mut program = [0x4800_0000u32.to_be_bytes(); 9];
        let mut i = 0;
        while i < POLLS.len() {
            let (reg, width) = POLLS[i];
            let opcode = if width == 2 { 40 } else { 32 };
            program[i] = d(opcode, 4 + i as u32, 3, reg as i32).to_be_bytes();
            i += 1;
        }
        program[i] = branch(PC + i as u32 * 4, PC, false).to_be_bytes();
        program
    }

    fn run(m: &mut Machine, id: u32, deadline: u64) {
        let interval = m.region_interval();
        let first = (id - 32) as usize;
        let count = (POLLS.len() + 1 - first) as u32;
        let start = m.time;
        if start + u64::from(count) >= m.fast_limit
            || (u32::from(interval) + count >= 2048 && start + u64::from(count) >= m.back_limit)
        {
            m.region_abort(deadline, 0, interval, m.cpu.pc, count << 16, 1);
            return;
        }
        let mask = m.region_mem_mask();
        for (offset, &(register, width)) in POLLS[first..].iter().enumerate() {
            let address = m.cpu.gpr[3] + u32::from(register);
            let load = if width == 2 {
                m.fast_load::<2>(mask, address)
            } else {
                m.fast_load::<4>(mask, address)
            };
            let (value, exit) = load
                .map_or_else(
                    || m.region_mmio_load(address, width, start + offset as u64),
                    |value| Some((value as u32, false)),
                )
                .expect("eligible polling reads can complete in the compiled region");
            m.cpu.gpr[4 + first + offset] = value;
            if exit {
                DEVICE_EXITS.set(DEVICE_EXITS.get() + 1);
                m.region_device_exit(
                    deadline,
                    offset as u32,
                    interval + offset as u16,
                    PC + (first + offset) as u32 * 4,
                );
                return;
            }
        }
        m.region_exit_branch(
            deadline,
            count,
            (interval + count as u16) & 2047,
            PC + POLLS.len() as u32 * 4,
            PC,
            0,
            m.back_limit,
        );
    }

    static TABLE: RuntimeTable = RuntimeTable {
        version: alchemii_runtime::INTERFACE_VERSION,
        regions: &[Region {
            module: 0,
            section: 0,
            address: Some(PC),
            original: poll_program().as_flattened(),
            entries: [
                32u32.to_be_bytes(),
                33u32.to_be_bytes(),
                34u32.to_be_bytes(),
                35u32.to_be_bytes(),
                36u32.to_be_bytes(),
                37u32.to_be_bytes(),
                38u32.to_be_bytes(),
                39u32.to_be_bytes(),
                40u32.to_be_bytes(),
            ]
            .as_flattened(),
            relocations: &[],
            unresolved_offset: None,
            run,
        }],
    };

    let execute = |fallback, irq| {
        let mut m = Machine::new(
            Config {
                core_hz: 1_000_000,
                ..Config::new(Profile::GameCube)
            },
            NullBus,
        );
        m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, Silent);
        m.install(&TABLE).unwrap();
        m.force_fallback(fallback);
        words(&mut m, 0x3000, &[0x4800_0000]);
        words(&mut m, 0x500, &[0x4800_0000]); // External interrupt handler.
        m.cpu.pc = 0x3000;
        m.write_spr(22, 0x7fff_ffff).unwrap();
        let write = |m: &mut Machine, address, width, value| {
            m.store(Store {
                access: Access { address, width },
                value,
            })
            .unwrap();
        };
        write(&mut m, DSP + 0x0a, 2, 0x800);
        assert_eq!(m.run(20), Stop::Budget);
        assert_eq!(
            m.load(Access {
                address: DSP + 4,
                width: 4
            })
            .unwrap(),
            0x8071_feed
        );
        let program: &[u16] = &[
            0x00de, 0xfffe, // Read CMBH and wait for a request.
            0x02c0, 0x8000, 0x029c, 0, 0x00d8, 0xffff, // Consume the request.
            0x00f8, 0xfffd, // Reply via DMBL.
            0x16fb, 1,      // Raise the DSP interrupt.
            0x0021, // Halt and cancel the processor deadline.
        ];
        let dsp_bytes: Vec<_> = program.iter().flat_map(|word| word.to_be_bytes()).collect();
        m.write_physical(0x8000, &dsp_bytes).unwrap();
        for mail in [
            0x80f3_a001,
            0x8000_8000,
            0x80f3_a002,
            dsp_bytes.len() as u64,
            0x80f3_c002,
            0,
            0x80f3_d001,
            0,
        ] {
            write(&mut m, DSP, 4, mail);
            assert_eq!(m.run(5), Stop::Budget);
        }

        assert_eq!(m.run(4096), Stop::Budget); // Let the idle DSP batch a checkpoint.
        write(&mut m, VI + 4, 4, 429);
        write(&mut m, VI + 0x0c, 4, 0x0003_0006);
        write(&mut m, VI + 0x10, 4, 0x0004_0005);
        write(&mut m, VI, 4, 0x0052_0003);
        write(&mut m, PI + 4, 4, if irq { 0x40 } else { 0 });
        write(&mut m, DSP + 0x0a, 2, 0x900);
        m.write_physical(PC & 0x7fff_ffff, poll_program().as_flattened())
            .unwrap();
        m.map_boot_memory();
        m.write_spr(540, 0xcc00_0003).unwrap();
        m.write_spr(541, 0x0c00_002a).unwrap();
        m.cpu.pc = PC;
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_EE;
        m.cpu.gpr[3] = MMIO;
        assert_eq!(m.run(180), Stop::Budget);
        assert_eq!(m.cpu.gpr[6] & 0x8000, 0);
        assert!(m.last_exception.is_none());
        assert_eq!(m.translated == 0, fallback);

        DEVICE_EXITS.set(0);
        write(&mut m, MMIO + 0x5000, 4, 0x8123_0123);
        assert_eq!(m.run(180), Stop::Budget);
        assert_eq!(m.last_exception.is_some(), irq);
        if !irq && !fallback {
            assert_ne!(
                DEVICE_EXITS.get(),
                0,
                "the DSP halt must retire a poll before exiting"
            );
        }
        let state = m.save_state().unwrap();
        let len = u32::from_be_bytes(state[8..12].try_into().unwrap()) as usize;
        let mut metadata: serde_json::Value = serde_json::from_slice(&state[12..12 + len]).unwrap();
        let execution = &metadata["hardware"]["dsp_interface"]["execution"];
        assert_eq!(execution["dsp_interrupts_sent"], 1);
        assert!(execution["instructions"].as_u64().unwrap() > 0);
        assert!(execution["skipped"].as_u64().unwrap() > 0);
        for field in ["code", "translated", "fallback", "force_fallback"] {
            metadata.as_object_mut().unwrap().remove(field);
        }
        metadata
    };

    for irq in [false, true] {
        let compiled = execute(false, irq);
        let fallback = execute(true, irq);
        for (field, value) in compiled.as_object().unwrap() {
            assert!(value == &fallback[field], "mismatch in {field}, irq={irq}");
        }
    }
}

#[test]
fn indirect_branches_dispatch_in_the_primary_binding_until_invalidation() {
    const PC: u32 = 0x8000_1000;
    const PROGRAM: [[u8; 4]; 7] = [
        0x4e80_0421u32.to_be_bytes(), // bctrl
        0x4e80_0420u32.to_be_bytes(), // bctr
        d(14, 4, 4, 1).to_be_bytes(),
        0x4800_0000u32.to_be_bytes(),
        d(14, 3, 3, 1).to_be_bytes(),
        mtspr(5, 9).to_be_bytes(),    // mtctr
        0x4e80_0020u32.to_be_bytes(), // blr
    ];

    fn run(m: &mut Machine, id: u32, deadline: u64) {
        m.init_call_table(&[&[block]], &[]);
        m.run_regions(id, deadline);
    }

    extern "C" fn block(m: &mut Machine, offset: u32, deadline: u64, depth: u32) -> u32 {
        let pc = PC + offset * 4;
        let interval = m.region_interval() + 1;
        let count = if offset == 4 { 3 } else { 1 };
        if m.time + u64::from(count) >= m.fast_limit {
            return m.region_abort(deadline, 0, interval - 1, pc, count << 16, depth);
        }
        match offset {
            0 => {
                let target = m.cpu.ctr;
                m.cpu.lr = pc + 4;
                match m.call_direct(
                    deadline,
                    1,
                    (depth << 16) | u32::from(interval),
                    pc,
                    target,
                    0,
                    m.call_guard(),
                ) {
                    Some(id) => id,
                    None => m.dispatch_next_id(m.cpu.pc),
                }
            }
            1 => {
                let id =
                    m.region_exit_branch(deadline, 1, interval, pc, m.cpu.ctr, 0, m.back_limit);
                assert_eq!(id, 34);
                id
            }
            4 => {
                m.cpu.gpr[3] += 1;
                m.cpu.ctr = m.cpu.gpr[5];
                m.cpu.pc = m.cpu.lr;
                m.sync_region(3, 0);
                assert_eq!(m.dispatch_next_id(m.cpu.pc), 33);
                0
            }
            _ => m.region_abort(deadline, 0, interval - 1, pc, 1 << 16, depth),
        }
    }

    static TABLE: RuntimeTable = RuntimeTable {
        version: alchemii_runtime::INTERFACE_VERSION,
        regions: &[Region {
            module: 0,
            section: 0,
            address: Some(PC),
            original: PROGRAM.as_flattened(),
            entries: [
                [0, 0, 0, 32],
                [0, 0, 0, 33],
                [0, 0, 0, 34],
                [0, 0, 0, 35],
                [0, 0, 0, 36],
                [0, 0, 0, 37],
                [0, 0, 0, 38],
            ]
            .as_flattened(),
            relocations: &[],
            unresolved_offset: None,
            run,
        }],
    };

    let execute = |fallback, invalidate| {
        let mut m = machine();
        m.install(&TABLE).unwrap();
        m.force_fallback(fallback);
        m.map_boot_memory();
        m.cpu.msr = ppc::MSR_IR | ppc::MSR_DR;
        m.write_physical(PC & 0x7fff_ffff, PROGRAM.as_flattened())
            .unwrap();

        // The callee changes CTR before returning, so the caller's bctr takes a second target.
        // Bind the section before starting the indirect call.
        m.cpu.ctr = PC + 16;
        m.cpu.gpr[5] = PC + 8;
        m.cpu.pc = PC + 12;
        assert_eq!(m.run(1), Stop::Budget);
        assert_eq!(m.dispatch_next_id(PC + 16), if fallback { 0 } else { 36 });
        if invalidate {
            words(&mut m, (PC & 0x7fff_ffff) + 16, &[d(14, 3, 3, 2)]);
            m.invalidate(PC + 16).unwrap();
            assert_eq!(m.dispatch_next_id(PC + 16), 0);
            assert_eq!(m.dispatch_next_id(PC), 0);
        }
        m.cpu.pc = PC;
        assert_eq!(m.run(8), Stop::Budget);
        (m.cpu.gpr[3], m.cpu.gpr[4], m.cpu.lr, m.cpu.pc, m.time)
    };

    for invalidate in [false, true] {
        let compiled = execute(false, invalidate);
        assert_eq!(compiled, execute(true, invalidate));
        assert_eq!(compiled, (1 + u32::from(invalidate), 1, PC + 4, PC + 12, 9));
    }
}

/// Play v2 code applies a block-ending `mtmsr` in place when it only keeps EE, clears it, or
/// sets it where `fast_mtmsr_ee` would neither refuse nor move the back limit, and leaves the
/// rest to `pprt_play_mtmsr_ee`. Whichever way it goes, the machine and the countdown must
/// equal what the helper alone gives, and each case that needs service (interrupts enabled
/// with one pending, a nearer decrementer deadline, a scheduled event, a DEC written in the
/// slice, a slice already past the limit, an instruction past the decrementer, user mode,
/// other MSR bits) must reach the helper.
#[cfg(feature = "play-layout")]
#[test]
fn inline_mtmsr_applies_only_writes_the_helper_would_apply_unchanged() {
    use alchemii_runtime::region_abi::{
        play_inline_mtmsr, play_layout, pprt_play_enter_slice, pprt_play_mtmsr_ee,
        pprt_refresh_limits,
    };
    const EE: u32 = ppc::MSR_EE;
    const RI: u32 = ppc::MSR_RI;
    const DEADLINE: u64 = 1_000_000;

    #[derive(Clone, Copy)]
    enum Setup {
        Plain,
        // Interrupts off with an external interrupt raised and not yet taken.
        PendingExternal,
        // A decrementer deadline a few hundred cycles away.
        NearDecrementer,
        // An external event scheduled after the slice started.
        ScheduledEvent,
        // The same event, with the limits recomputed in the running slice.
        ScheduledEventLimited,
        // DEC written (far away) after the slice started.
        DecrementerWritten,
    }

    struct Silent;
    impl alchemii_runtime::Host for Silent {}

    /// A machine in a slice entered with `start` as the MSR and running with `old`, and the
    /// countdown after the `mtmsr`: `spent` cycles into the slice (more than the slice when
    /// `spent` exceeds it, as an unchecked stretch can run).
    fn started(start: u32, old: u32, setup: Setup, spent: i32) -> (Machine, i32) {
        let mut m = machine();
        m.attach_gamecube(
            alchemii_runtime::HardwareConfig::default(),
            Vec::new(),
            None,
            Silent,
        );
        m.write_spr(
            22,
            if matches!(setup, Setup::NearDecrementer) {
                40
            } else {
                0x7fff_ffff
            },
        )
        .unwrap();
        if matches!(setup, Setup::PendingExternal) {
            // A guest parked in `b .` services the event at its first boundary; with EE off
            // the interrupt stays pending.
            words(&mut m, 0, &[0x4800_0000]);
            m.schedule(0, Event::External(true));
            assert_eq!(m.run(64), Stop::Budget);
        }
        m.cpu.msr = start;
        pprt_refresh_limits(&mut m, DEADLINE);
        let cd = pprt_play_enter_slice(&mut m, DEADLINE);
        assert!(
            cd > 0,
            "the slice starts: {cd} at msr {start:#x} time {}",
            m.time
        );
        m.cpu.msr = old;
        if matches!(setup, Setup::ScheduledEvent | Setup::ScheduledEventLimited) {
            let at = m.time + 200;
            m.schedule(at, Event::External(true));
        }
        if matches!(setup, Setup::ScheduledEventLimited) {
            pprt_refresh_limits(&mut m, DEADLINE);
        }
        if matches!(setup, Setup::DecrementerWritten) {
            m.write_spr(22, 0x7fff_0000).unwrap();
        }
        (m, cd - spent)
    }

    fn slice_end(m: &Machine) -> u64 {
        let offset = play_layout().slice_end as usize;
        // SAFETY: The offset is that of the `u64` field `PlayState::slice_end`.
        unsafe {
            std::ptr::from_ref(m)
                .cast::<u8>()
                .add(offset)
                .cast::<u64>()
                .read_unaligned()
        }
    }

    // (name, MSR at the slice start, old MSR, new MSR, setup, cycles spent, in place)
    let user = ppc::MSR_PR;
    let near = Setup::NearDecrementer;
    let cases = [
        ("clear EE", EE, EE, 0, Setup::Plain, 0, true),
        (
            "same MSR with EE",
            EE,
            EE | RI,
            EE | RI,
            Setup::Plain,
            0,
            true,
        ),
        ("same MSR without EE", 0, 0, 0, Setup::Plain, 0, true),
        ("RI only", EE, EE, EE | RI, Setup::Plain, 0, true),
        ("clear EE and RI", EE, EE | RI, 0, Setup::Plain, 0, true),
        ("set EE", 0, 0, EE, Setup::Plain, 0, true),
        ("set EE late in the slice", 0, 0, EE, Setup::Plain, 40, true),
        ("set EE and RI", 0, 0, EE | RI, Setup::Plain, 0, true),
        ("set EE after clearing it", EE, 0, EE, Setup::Plain, 8, true),
        (
            "set EE with an interrupt pending",
            0,
            0,
            EE,
            Setup::PendingExternal,
            0,
            false,
        ),
        ("set EE near the decrementer", 0, 0, EE, near, 0, false),
        (
            "set EE again before the decrementer",
            EE,
            0,
            EE,
            near,
            8,
            true,
        ),
        (
            "set EE again past the decrementer",
            EE,
            0,
            EE,
            near,
            600,
            false,
        ),
        ("clear EE near the decrementer", EE, EE, 0, near, 0, true),
        (
            "clear EE with an event scheduled",
            EE,
            EE,
            0,
            Setup::ScheduledEvent,
            0,
            false,
        ),
        (
            "set EE with an event scheduled",
            0,
            0,
            EE,
            Setup::ScheduledEvent,
            0,
            false,
        ),
        (
            "same EE with an event scheduled",
            EE,
            EE,
            EE | RI,
            Setup::ScheduledEvent,
            0,
            true,
        ),
        (
            "clear EE after the limit moved in",
            EE,
            EE,
            0,
            Setup::ScheduledEventLimited,
            0,
            false,
        ),
        (
            "same MSR after the limit moved in",
            0,
            0,
            0,
            Setup::ScheduledEventLimited,
            0,
            false,
        ),
        (
            "set EE after DEC was written",
            0,
            0,
            EE,
            Setup::DecrementerWritten,
            0,
            false,
        ),
        (
            "set EE in user mode",
            0,
            user,
            user | EE,
            Setup::Plain,
            0,
            false,
        ),
        ("user mode", EE | user, EE | user, 0, Setup::Plain, 0, false),
        (
            "other bit",
            EE,
            EE,
            EE | ppc::MSR_FP,
            Setup::Plain,
            0,
            false,
        ),
        (
            "set EE and another bit",
            0,
            0,
            EE | ppc::MSR_FP,
            Setup::Plain,
            0,
            false,
        ),
        (
            "clear EE and another bit",
            EE,
            EE | ppc::MSR_FP,
            0,
            Setup::Plain,
            0,
            false,
        ),
    ];
    for (name, start, old, new, setup, spent, in_place) in cases {
        let (mut fast, cd) = started(start, old, setup, spent);
        let (mut reference, same) = started(start, old, setup, spent);
        assert_eq!(cd, same, "{name}: both slices start alike");
        let want = pprt_play_mtmsr_ee(&mut reference, cd, new, DEADLINE);
        if name.contains("interrupt pending") {
            assert_eq!(
                want,
                i32::MIN,
                "{name}: the helper refuses to enable interrupts"
            );
        }
        if name == "set EE near the decrementer" {
            assert!(want < cd, "{name}: enabling shortens the slice");
        }
        let placed = play_inline_mtmsr(&mut fast, new, cd);
        assert_eq!(placed, in_place, "{name}: in place");
        let got = if placed {
            cd
        } else {
            pprt_play_mtmsr_ee(&mut fast, cd, new, DEADLINE)
        };
        assert_eq!(got, want, "{name}: countdown");
        assert_eq!(fast.cpu.msr, reference.cpu.msr, "{name}: MSR");
        assert_eq!(fast.time, reference.time, "{name}: time");
        assert_eq!(
            (fast.back_limit, fast.fast_limit),
            (reference.back_limit, reference.fast_limit),
            "{name}: limits"
        );
        assert_eq!(slice_end(&fast), slice_end(&reference), "{name}: slice");
        assert!(
            fast.save_state().unwrap() == reference.save_state().unwrap(),
            "{name}: machine state"
        );
    }
}

/// The first instruction of a three-word wait loop ends a direct block.
/// An external event that comes due there waits for the backward branch,
/// even though the host has to unwind on the forward fall-through.
#[cfg(feature = "play-layout")]
#[test]
fn play_waits_for_the_loop_edge_to_deliver_an_external_interrupt() {
    use alchemii_runtime::region_abi::{
        pprt_boundary_step, pprt_play_after_unwind, pprt_play_enter_slice, pprt_play_rfi,
        pprt_refresh_limits,
    };
    const PC: u32 = 0x1000;
    const DEADLINE: u64 = 100;
    const ISYNC: u32 = 0x4c00_012c;
    let mut exact = machine();
    let mut play = machine();
    for m in [&mut exact, &mut play] {
        words(m, PC, &[ISYNC, d(14, 3, 3, 1), branch(PC + 8, PC, false)]);
        m.cpu.pc = PC;
        m.cpu.msr = ppc::MSR_EE;
        m.write_spr(22, 0x7fff_ffff).unwrap();
        pprt_refresh_limits(m, DEADLINE);
    }
    let cd = pprt_play_enter_slice(&mut play, DEADLINE);
    assert!(cd > 3);
    // As in the isync test, schedule the event after entering the slice.
    exact.schedule(1, Event::External(true));
    play.schedule(1, Event::External(true));
    for (cycle, expected_pc) in [(1, PC + 4), (2, PC + 8), (3, 0x500)] {
        pprt_boundary_step(&mut exact, DEADLINE);
        if cycle == 1 {
            assert_eq!(pprt_play_rfi(&mut play, cd, DEADLINE, PC, ISYNC), 0);
            pprt_play_after_unwind(&mut play, DEADLINE, 0);
        } else {
            pprt_boundary_step(&mut play, DEADLINE);
        }
        assert_eq!((exact.time, exact.cpu.pc), (cycle, expected_pc));
        assert_eq!((play.time, play.cpu.pc), (cycle, expected_pc));
        assert_eq!(play.last_exception, exact.last_exception);
        assert_eq!(play.last_exception.is_some(), cycle == 3);
    }
    let event = play.last_exception.unwrap();
    assert_eq!(
        (event.kind, event.time, event.srr0),
        (Fault::External, 3, PC)
    );
}

/// `pprt_play_rfi` runs a block-ending `rfi` of a direct Play function in the runtime and
/// lets the function continue only where dispatch would go straight on to the target. Where
/// it refuses, the machine must be exactly as after today's path (abort, unwind, then the
/// instruction and dispatch in `pprt_play_after_unwind`): PC, MSR, SRR0/SRR1, time and the
/// saved state, with the interrupt or exception taken at the same point. Without installed
/// code, cases that could continue stop at the target lookup.
#[cfg(feature = "play-layout")]
#[test]
fn play_rfi_matches_the_unwound_evaluator_path() {
    use alchemii_runtime::RfiUnwind::{self, *};
    use alchemii_runtime::region_abi::{
        pprt_play_abort, pprt_play_after_unwind, pprt_play_enter_slice, pprt_play_rfi,
        pprt_refresh_limits,
    };
    const EE: u32 = ppc::MSR_EE;
    const RI: u32 = ppc::MSR_RI;
    const BASE: u32 = ppc::MSR_ME | ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_FP | RI;
    const RFI: u32 = 0x4c00_0064;
    const PC: u32 = 0x1000;
    const DEADLINE: u64 = 1_000_000;

    #[derive(Clone, Copy, PartialEq)]
    enum Setup {
        Plain,
        // Interrupts off with an external interrupt raised and not yet taken.
        PendingExternal,
        // An external event due now, scheduled after the slice started.
        EventDue,
        // The run deadline is the block's start.
        AtDeadline,
        // The direct functions were entered from a region outside the direct ABI.
        Nested,
    }

    struct Silent;
    impl alchemii_runtime::Host for Silent {}

    fn started(msr: u32, srr0: u32, srr1: u32, setup: Setup) -> (Machine, i32, u64) {
        let mut m = machine();
        m.attach_gamecube(
            alchemii_runtime::HardwareConfig::default(),
            Vec::new(),
            None,
            Silent,
        );
        m.write_spr(22, 0x7fff_ffff).unwrap();
        if setup == Setup::PendingExternal {
            words(&mut m, 0, &[0x4800_0000]);
            m.schedule(0, Event::External(true));
            assert_eq!(m.run(64), Stop::Budget);
        }
        m.cpu.spr[26] = srr0;
        m.cpu.spr[27] = srr1;
        m.cpu.msr = msr;
        pprt_refresh_limits(&mut m, DEADLINE);
        let cd = pprt_play_enter_slice(&mut m, DEADLINE);
        assert!(cd > 10, "the slice starts: {cd}");
        // Ten instructions of the slice ran before the block.
        let cd = cd - 10;
        let mut deadline = DEADLINE;
        if setup == Setup::EventDue {
            let now = m.time;
            m.schedule(now, Event::External(true));
        }
        if setup == Setup::AtDeadline {
            deadline = m.time + 10;
        }
        if setup == Setup::Nested {
            // As the trampoline of a region called at dispatch depth one stores it.
            let offset = alchemii_runtime::region_abi::play_layout().entry_depth as usize;
            // SAFETY: The offset is that of the `u32` field `PlayState::entry_depth`.
            unsafe {
                std::ptr::from_mut(&mut m)
                    .cast::<u8>()
                    .add(offset)
                    .cast::<u32>()
                    .write_unaligned(1);
            }
        }
        (m, cd, deadline)
    }

    // (name, old MSR, SRR0, SRR1, setup, reason, PC after)
    let cases: [(&str, u32, u32, u32, Setup, RfiUnwind, u32); 11] = [
        ("same MSR", BASE, 0x2000, BASE, Setup::Plain, Target, 0x2000),
        (
            "low bits of SRR0",
            BASE,
            0x2003,
            BASE,
            Setup::Plain,
            Target,
            0x2000,
        ),
        (
            "backward target",
            BASE,
            0x0800,
            BASE,
            Setup::Plain,
            Target,
            0x0800,
        ),
        (
            "clear EE",
            BASE | EE,
            0x2000,
            BASE,
            Setup::Plain,
            Target,
            0x2000,
        ),
        (
            "set EE with an interrupt pending",
            BASE,
            0x2000,
            BASE | EE,
            Setup::PendingExternal,
            Exception,
            0x500,
        ),
        (
            "FP toggled",
            BASE,
            0x2000,
            BASE & !ppc::MSR_FP,
            Setup::Plain,
            Msr,
            0x2000,
        ),
        (
            "translation off",
            BASE,
            0x2000,
            BASE & !ppc::MSR_IR,
            Setup::Plain,
            Msr,
            0x2000,
        ),
        (
            "user mode",
            BASE | ppc::MSR_PR,
            0x2000,
            BASE,
            Setup::Plain,
            Exception,
            0x700,
        ),
        (
            "event due",
            BASE,
            0x2000,
            BASE,
            Setup::EventDue,
            Service,
            0x2000,
        ),
        (
            "at the deadline",
            BASE,
            0x2000,
            BASE,
            Setup::AtDeadline,
            Stopped,
            PC,
        ),
        (
            "entered from a nested region",
            BASE,
            0x2000,
            BASE,
            Setup::Nested,
            Nested,
            0x2000,
        ),
    ];
    for (name, msr, srr0, srr1, setup, reason, pc_after) in cases {
        let (mut reference, cd, deadline) = started(msr, srr0, srr1, setup);
        let (mut fast, same, _) = started(msr, srr0, srr1, setup);
        assert_eq!(cd, same, "{name}: both slices start alike");

        let depth = u32::from(setup == Setup::Nested);
        pprt_play_abort(&mut reference, cd, deadline, PC, RFI, 2);
        let want = pprt_play_after_unwind(&mut reference, deadline, depth);

        let id = pprt_play_rfi(&mut fast, cd, deadline, PC, RFI);
        assert_eq!(id, 0, "{name}: nothing is translated here");
        let got = pprt_play_after_unwind(&mut fast, deadline, depth);
        assert_eq!(got, want, "{name}: dispatch id");

        let stats = fast.play_rfi_stats();
        assert_eq!(stats.inline, 0, "{name}");
        let mut expected = [0; Slice as usize + 1];
        expected[reason as usize] = 1;
        assert_eq!(stats.unwound, expected, "{name}: reason");
        assert_eq!(fast.cpu.pc, pc_after, "{name}: PC");
        assert_eq!(fast.cpu.pc, reference.cpu.pc, "{name}: PC");
        assert_eq!(fast.cpu.msr, reference.cpu.msr, "{name}: MSR");
        assert_eq!(fast.time, reference.time, "{name}: time");
        assert_eq!(fast.translated, reference.translated, "{name}: retired");
        assert_eq!(
            fast.cpu.spr[26..28],
            reference.cpu.spr[26..28],
            "{name}: SRR0/SRR1"
        );
        if reason != Exception {
            assert_eq!(
                fast.cpu.spr[26..28],
                [srr0, srr1],
                "{name}: SRR0/SRR1 untouched"
            );
        }
        if reason == Msr {
            assert_eq!(
                stats.msr_bits,
                (msr ^ srr1) & !(EE | RI),
                "{name}: changed bits"
            );
        }
        assert_eq!(
            fast.fallback_counts().not_open_coded,
            reference.fallback_counts().not_open_coded,
            "{name}: an rfi left to dispatch still counts as not open-coded"
        );
        assert!(
            fast.save_state().unwrap() == reference.save_state().unwrap(),
            "{name}: machine state"
        );
    }
}

/// `pprt_play_rfi` also runs a block-ending `isync`, whose target is the next instruction.
/// Where it refuses, the machine must be exactly as after the abort, unwind and dispatch in
/// `pprt_play_after_unwind`, and the refusal is counted for `isync`, not `rfi`. Without
/// installed code, cases that could continue stop at the target lookup.
#[cfg(feature = "play-layout")]
#[test]
fn play_isync_matches_the_unwound_evaluator_path() {
    use alchemii_runtime::RfiUnwind::{self, *};
    use alchemii_runtime::region_abi::{
        pprt_play_abort, pprt_play_after_unwind, pprt_play_enter_slice, pprt_play_rfi,
        pprt_play_rfi_enter, pprt_refresh_limits,
    };
    const BASE: u32 = ppc::MSR_ME | ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_FP | ppc::MSR_RI;
    const ISYNC: u32 = 0x4c00_012c;
    const PC: u32 = 0x1000;
    const DEADLINE: u64 = 1_000_000;

    #[derive(Clone, Copy, PartialEq)]
    enum Setup {
        Plain,
        EventDue,
        AtDeadline,
        Nested,
    }

    struct Silent;
    impl alchemii_runtime::Host for Silent {}

    fn started(msr: u32, setup: Setup) -> (Machine, i32, u64) {
        let mut m = machine();
        m.attach_gamecube(
            alchemii_runtime::HardwareConfig::default(),
            Vec::new(),
            None,
            Silent,
        );
        m.write_spr(22, 0x7fff_ffff).unwrap();
        m.cpu.spr[26] = 0x2000;
        m.cpu.spr[27] = BASE;
        m.cpu.msr = msr;
        pprt_refresh_limits(&mut m, DEADLINE);
        let cd = pprt_play_enter_slice(&mut m, DEADLINE);
        assert!(cd > 10, "the slice starts: {cd}");
        let cd = cd - 10;
        let mut deadline = DEADLINE;
        if setup == Setup::EventDue {
            let now = m.time;
            m.schedule(now, Event::External(true));
        }
        if setup == Setup::AtDeadline {
            deadline = m.time + 10;
        }
        if setup == Setup::Nested {
            let offset = alchemii_runtime::region_abi::play_layout().entry_depth as usize;
            // SAFETY: The offset is that of the `u32` field `PlayState::entry_depth`.
            unsafe {
                std::ptr::from_mut(&mut m)
                    .cast::<u8>()
                    .add(offset)
                    .cast::<u32>()
                    .write_unaligned(1);
            }
        }
        (m, cd, deadline)
    }

    // (name, MSR, setup, reason, PC after)
    let cases: [(&str, u32, Setup, RfiUnwind, u32); 5] = [
        ("plain", BASE, Setup::Plain, Target, PC + 4),
        (
            "user mode",
            BASE | ppc::MSR_PR,
            Setup::Plain,
            Target,
            PC + 4,
        ),
        ("event due", BASE, Setup::EventDue, Service, PC + 4),
        ("at the deadline", BASE, Setup::AtDeadline, Stopped, PC),
        (
            "entered from a nested region",
            BASE,
            Setup::Nested,
            Nested,
            PC + 4,
        ),
    ];
    for (name, msr, setup, reason, pc_after) in cases {
        let (mut reference, cd, deadline) = started(msr, setup);
        let (mut fast, same, _) = started(msr, setup);
        assert_eq!(cd, same, "{name}: both slices start alike");

        let depth = u32::from(setup == Setup::Nested);
        pprt_play_abort(&mut reference, cd, deadline, PC, ISYNC, 2);
        let want = pprt_play_after_unwind(&mut reference, deadline, depth);

        let id = pprt_play_rfi(&mut fast, cd, deadline, PC, ISYNC);
        assert_eq!(id, 0, "{name}: nothing is translated here");
        let got = pprt_play_after_unwind(&mut fast, deadline, depth);
        assert_eq!(got, want, "{name}: dispatch id");

        let stats = fast.play_isync_stats();
        assert_eq!(stats.inline, 0, "{name}");
        let mut expected = [0; Slice as usize + 1];
        expected[reason as usize] = 1;
        assert_eq!(stats.unwound, expected, "{name}: reason");
        assert_eq!(stats.msr_bits, 0, "{name}");
        assert_eq!(fast.play_rfi_stats().unwound, [0; Slice as usize + 1]);
        assert_eq!(fast.cpu.pc, pc_after, "{name}: PC");
        assert_eq!(fast.cpu.pc, reference.cpu.pc, "{name}: PC");
        assert_eq!(fast.cpu.msr, reference.cpu.msr, "{name}: MSR");
        assert_eq!(fast.time, reference.time, "{name}: time");
        assert_eq!(fast.translated, reference.translated, "{name}: retired");
        assert_eq!(
            fast.unopened_kinds().summary(),
            reference.unopened_kinds().summary(),
            "{name}: an isync left to dispatch still counts as not open-coded"
        );
        assert!(
            fast.save_state().unwrap() == reference.save_state().unwrap(),
            "{name}: machine state"
        );
    }

    // A target that is not a direct function's block is counted for `isync` as well.
    let (mut fast, _, _) = started(BASE, Setup::Plain);
    assert_eq!(pprt_play_rfi_enter(&mut fast, DEADLINE, 0, ISYNC), 0);
    assert_eq!(fast.play_isync_stats().unwound[Target as usize], 1);
    assert_eq!(fast.unopened_kinds().summary(), "isync=1");
}
