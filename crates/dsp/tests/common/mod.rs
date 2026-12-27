#![allow(dead_code)]
use alchemii_dsp::{Bus, Core, Event};

pub const FLAGS: u16 = 0x00FF;

#[derive(Clone)]
pub struct TestBus {
    pub registers: [u16; 256],
    pub writes: Vec<(u16, u16)>,
}

impl TestBus {
    pub fn new() -> Self {
        Self {
            registers: [0; 256],
            writes: Vec::new(),
        }
    }
}

impl Bus for TestBus {
    fn read_register(&mut self, address: u16) -> u16 {
        self.registers[(address - 0xFF00) as usize]
    }

    fn write_register(&mut self, address: u16, value: u16) {
        self.registers[(address - 0xFF00) as usize] = value;
        self.writes.push((address, value));
    }
}

pub fn program(program: &[u16]) -> Core {
    let mut core = Core::new();
    core.instruction_memory_mut()[..program.len()].copy_from_slice(program);
    core.start(0);
    core
}

pub fn one(program: &[u16]) -> Core {
    let mut core = self::program(program);
    let mut bus = TestBus::new();
    assert_eq!(core.step(&mut bus), Event::None);
    core
}

pub fn ax(core: &mut Core, which: usize, high: u16, low: u16) {
    core.set_register(24 + which as u8, low);
    core.set_register(26 + which as u8, high);
}

pub fn flags(core: &Core) -> u16 {
    core.status() & FLAGS
}

pub fn sign40(value: i64) -> i64 {
    let value = value & ((1_i64 << 40) - 1);
    if value & (1_i64 << 39) != 0 {
        value | !((1_i64 << 40) - 1)
    } else {
        value
    }
}
