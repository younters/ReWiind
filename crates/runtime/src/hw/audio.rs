use super::{Context, merge, read_word, write_word};
use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Audio {
    control: u32,
    volume: u32,
    target: u32,
    counter: u32,
    fraction: u64,
    updated: u64,
}

impl Audio {
    pub fn valid_state(&self, time: u64) -> bool {
        self.updated <= time
    }
    fn rate(&self) -> u64 {
        if self.control & 1 == 0 {
            0
        } else if self.control & 2 == 0 {
            32_000
        } else {
            48_000
        }
    }

    pub fn dsp_rate(&self) -> u32 {
        if self.control & (1 << 6) == 0 {
            48_000
        } else {
            32_000
        }
    }

    fn distance(&self) -> u64 {
        let distance = self.target.wrapping_sub(self.counter);
        if distance == 0 {
            1 << 32
        } else {
            distance.into()
        }
    }

    pub fn interrupt(&self) -> bool {
        self.control & 12 == 12
    }

    pub fn deadline(&self, hz: u32) -> u64 {
        if self.rate() == 0 || self.control & 8 != 0 {
            u64::MAX
        } else {
            self.updated.saturating_add(
                (self.distance() * u64::from(hz) - self.fraction).div_ceil(self.rate()),
            )
        }
    }

    pub fn service(&mut self, time: u64, hz: u32) {
        let elapsed = time - self.updated;
        let samples = u128::from(self.fraction) + u128::from(elapsed) * u128::from(self.rate());
        let count = samples / u128::from(hz);
        if count >= u128::from(self.distance()) {
            self.control |= 8;
        }
        self.counter = self.counter.wrapping_add(count as u32);
        self.updated = time;
        self.fraction = (samples % u128::from(hz)) as u64;
    }

    pub fn read(&mut self, offset: u32, width: u8, cx: &Context<'_>) -> Option<u32> {
        self.service(cx.time, cx.hz);
        read_word(offset, width, |reg| {
            [self.control, self.volume, self.counter, self.target]
                .get(reg)
                .copied()
        })
    }

    pub fn write(&mut self, offset: u32, width: u8, value: u32, cx: &Context<'_>) -> bool {
        self.service(cx.time, cx.hz);
        write_word(offset, width, value, |reg, mask, bits| {
            match reg {
                0 => {
                    self.control &= !(bits & 8);
                    merge(&mut self.control, mask & 0x57, bits);
                    if bits & 0x20 != 0 {
                        self.counter = 0;
                        self.fraction = 0;
                    }
                }
                1 => merge(&mut self.volume, mask & 0xffff, bits),
                2 => {}
                3 => merge(&mut self.target, mask, bits),
                _ => return false,
            }
            true
        })
    }
}
