use serde::{Deserialize, Serialize};

const COEF_START: u16 = 0xFFA0;
const FORMAT: u16 = 0xFFD1;
const UNKNOWN: u16 = 0xFFD2;
const RAW: u16 = 0xFFD3;
const START_HIGH: u16 = 0xFFD4;
const START_LOW: u16 = 0xFFD5;
const END_HIGH: u16 = 0xFFD6;
const END_LOW: u16 = 0xFFD7;
const CURRENT_HIGH: u16 = 0xFFD8;
const CURRENT_LOW: u16 = 0xFFD9;
const PRED_SCALE: u16 = 0xFFDA;
const YN1: u16 = 0xFFDB;
const YN2: u16 = 0xFFDC;
const SAMPLE: u16 = 0xFFDD;
const GAIN: u16 = 0xFFDE;
const ACIN: u16 = 0xFFDF;

/// Byte-addressed sample memory.
pub trait Memory {
    fn read(&self, address: u32) -> u8;
    fn write(&mut self, address: u32, value: u8);
}

/// Accelerator address-overflow exception levels 3, 4, and 5.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overflow {
    RawRead,
    RawWrite,
    Sample,
}

impl Overflow {
    pub fn level(self) -> u8 {
        match self {
            Self::RawRead => 3,
            Self::RawWrite => 4,
            Self::Sample => 5,
        }
    }
}

/// Sample decoder and streaming addresses.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accelerator {
    coefficients: [u16; 16],
    format: u16,
    unknown: u16,
    start: u32,
    end: u32,
    current: u32,
    pred_scale: u16,
    yn1: u16,
    yn2: u16,
    gain: u16,
    acin: u16,
    stopped: bool,
}

impl Accelerator {
    /// True for the data addresses this component answers: 0xFFA0..=0xFFAF and 0xFFD1..=0xFFDF.
    pub fn owns(address: u16) -> bool {
        (COEF_START..=0xFFAF).contains(&address) || (FORMAT..=ACIN).contains(&address)
    }

    /// Whether an IFX read can access sample memory or advance the decoder.
    pub fn touches_memory_on_read(address: u16) -> bool {
        matches!(address, RAW | SAMPLE)
    }

    /// Whether an IFX write can access sample memory.
    pub fn touches_memory_on_write(address: u16) -> bool {
        address == RAW
    }

    pub fn read(&mut self, address: u16, memory: &dyn Memory) -> (u16, Option<Overflow>) {
        if !Self::owns(address) {
            return (0, None);
        }
        match address {
            COEF_START..=0xFFAF => {
                let index = usize::from(address - COEF_START);
                (self.coefficients[index], None)
            }
            FORMAT => (self.format, None),
            UNKNOWN => (self.unknown, None),
            RAW => {
                let size = self.format & 3;
                let value = self.read_unit(self.current, size, memory);
                (value, self.advance(Overflow::RawRead))
            }
            START_HIGH => ((self.start >> 16) as u16, None),
            START_LOW => (self.start as u16, None),
            END_HIGH => ((self.end >> 16) as u16, None),
            END_LOW => (self.end as u16, None),
            CURRENT_HIGH => ((self.current >> 16) as u16, None),
            CURRENT_LOW => (self.current as u16, None),
            PRED_SCALE => (self.pred_scale, None),
            YN1 => (self.yn1, None),
            YN2 => (self.yn2, None),
            SAMPLE if self.stopped => (0, None),
            SAMPLE => self.read_sample(memory),
            GAIN => (self.gain, None),
            ACIN => (self.acin, None),
            _ => (0, None),
        }
    }

    pub fn write(&mut self, address: u16, value: u16, memory: &mut dyn Memory) -> Option<Overflow> {
        if !Self::owns(address) {
            return None;
        }
        match address {
            COEF_START..=0xFFAF => {
                let index = usize::from(address - COEF_START);
                self.coefficients[index] = value;
            }
            FORMAT => self.format = value,
            UNKNOWN => self.unknown = value,
            RAW => return self.write_raw(value, memory),
            START_HIGH => self.start = (self.start & 0xFFFF) | (u32::from(value) << 16),
            START_LOW => self.start = (self.start & 0xFFFF_0000) | u32::from(value),
            END_HIGH => self.end = (self.end & 0xFFFF) | (u32::from(value) << 16),
            END_LOW => self.end = (self.end & 0xFFFF_0000) | u32::from(value),
            CURRENT_HIGH => self.current = (self.current & 0xFFFF) | (u32::from(value) << 16),
            CURRENT_LOW => self.current = (self.current & 0xFFFF_0000) | u32::from(value),
            PRED_SCALE => self.pred_scale = value,
            YN1 => self.yn1 = value,
            YN2 => {
                self.yn2 = value;
                self.stopped = false;
            }
            SAMPLE => {}
            GAIN => self.gain = value,
            ACIN => self.acin = value,
            _ => {}
        }
        None
    }

    fn coefficient_pair(&self) -> (i64, i64) {
        let index = usize::from((self.pred_scale >> 4) & 7) * 2;
        (
            i64::from(self.coefficients[index] as i16),
            i64::from(self.coefficients[index + 1] as i16),
        )
    }

    fn filter(&self, input: i64, shift: u32) -> i16 {
        let (a1, a2) = self.coefficient_pair();
        let x = input + a1 * i64::from(self.yn1 as i16) + a2 * i64::from(self.yn2 as i16);
        (x >> shift).clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16
    }

    fn read_unit(&self, address: u32, size: u16, memory: &dyn Memory) -> u16 {
        let byte_address = match size & 3 {
            0 => address / 2,
            1 => address,
            _ => {
                let Some(byte_address) = address.checked_mul(2) else {
                    return 0;
                };
                byte_address
            }
        };
        let byte = memory.read(byte_address);
        match size & 3 {
            0 => {
                if address & 1 == 0 {
                    u16::from(byte >> 4)
                } else {
                    u16::from(byte & 15)
                }
            }
            1 => u16::from(byte),
            _ => (u16::from(byte) << 8) | u16::from(memory.read(byte_address + 1)),
        }
    }

    fn signed_sample(value: u16, size: u16) -> i64 {
        match size {
            0 => i64::from(((value as i16) << 12) >> 12),
            1 => i64::from(value as i8),
            _ => i64::from(value as i16),
        }
    }

    fn decode(&mut self, memory: &dyn Memory) -> i16 {
        let mode = (self.format >> 2) & 3;
        if mode == 0 {
            if self.current & 15 == 0 {
                self.pred_scale = u16::from(memory.read(self.current / 2));
                self.current = self.current.wrapping_add(2);
            }
            let nibble = i64::from(self.read_unit(self.current, 0, memory));
            let n = if nibble & 8 != 0 { nibble - 16 } else { nibble };
            let scale = u32::from(self.pred_scale & 15);
            let (a1, a2) = self.coefficient_pair();
            let x = ((n << scale) << 11)
                + 1024
                + a1 * i64::from(self.yn1 as i16)
                + a2 * i64::from(self.yn2 as i16);
            return (x >> 11).clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        }

        let size = self.format & 3;
        let raw = match mode {
            1 | 3 => self.acin,
            _ => self.read_unit(self.current, size, memory),
        };
        let raw = Self::signed_sample(raw, size);
        let shift = match (self.format >> 4) & 3 {
            0 => 11,
            1 | 3 => 0,
            _ => 16,
        };
        self.filter(raw * i64::from(self.gain as i16), shift)
    }

    fn read_sample(&mut self, memory: &dyn Memory) -> (u16, Option<Overflow>) {
        let result = self.decode(memory);
        self.yn2 = self.yn1;
        self.yn1 = result as u16;
        let overflow = if (self.format >> 2) & 3 == 1 {
            None
        } else {
            self.advance(Overflow::Sample)
        };
        self.stopped = overflow.is_some();
        (result as u16, overflow)
    }

    fn advance(&mut self, overflow: Overflow) -> Option<Overflow> {
        if self.current == self.end {
            self.current = self.start;
            Some(overflow)
        } else {
            self.current = self.current.wrapping_add(1);
            None
        }
    }

    fn write_raw(&mut self, value: u16, memory: &mut dyn Memory) -> Option<Overflow> {
        if self.current & 0x8000_0000 == 0 {
            return None;
        }
        let address = (self.current & 0x7FFF_FFFF).wrapping_mul(2);
        memory.write(address, (value >> 8) as u8);
        memory.write(address.wrapping_add(1), value as u8);
        self.advance(Overflow::RawWrite)
    }
}
