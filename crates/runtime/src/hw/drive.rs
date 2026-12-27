use super::{Context, HardwareConfig, ReadRequest, merge, micros, read_word, write_word};
use alchemii_wii::disc_timing::positioning_us;
use serde::{Deserialize, Serialize};

const ADDRESS_MASK: u32 = 0x03ff_ffe0;
const IRQ: u32 = 0x54;
const MASK: u32 = 0x2a;
const OUT_OF_RANGE: u32 = 0x0005_2100;
const PROTOCOL: u32 = 0x0004_0800;

#[derive(Serialize, Deserialize)]
enum Command {
    Read {
        offset: u64,
        address: u32,
        size: u32,
    },
    Inquiry {
        address: u32,
    },
    Seek(u64),
    RequestError,
    AudioStatus,
    NoData,
    Break,
    Error(u32),
}

#[derive(Serialize, Deserialize)]
pub(super) struct Drive {
    regs: [u32; 9],
    disc_size: Option<u64>,
    /// Where the last read, or seek, left the head.
    last_read_end: Option<u64>,
    error: u32,
    pending: Option<(u64, Command)>,
    waiting: Option<(u64, u32, u32)>,
}

impl Drive {
    pub fn new(disc_size: Option<u64>) -> Self {
        Self {
            regs: [0; 9],
            disc_size,
            last_read_end: None,
            error: 0,
            pending: None,
            waiting: None,
        }
    }

    pub fn cover(&mut self, open: bool) {
        if open != (self.regs[1] & 1 != 0) {
            self.regs[1] = self.regs[1] & !1 | u32::from(open) | 4;
            self.last_read_end = None;
        }
    }

    pub fn deadline(&self) -> u64 {
        self.pending.as_ref().map_or(u64::MAX, |(time, _)| *time)
    }

    pub fn interrupt(&self) -> bool {
        self.regs[0] & (self.regs[0] << 1) & IRQ != 0 || self.regs[1] & 6 == 6
    }

    pub fn read(&self, offset: u32, width: u8) -> Option<u32> {
        read_word(offset, width, |reg| {
            if reg == 9 {
                Some(0)
            } else {
                self.regs.get(reg).copied()
            }
        })
    }

    pub fn write(
        &mut self,
        offset: u32,
        width: u8,
        value: u32,
        cx: &Context<'_>,
        cfg: &HardwareConfig,
    ) -> bool {
        write_word(offset, width, value, |reg, mask, bits| {
            match reg {
                0 => {
                    self.regs[0] &= !(bits & IRQ);
                    merge(&mut self.regs[0], mask & MASK, bits);
                    if bits & 1 != 0 {
                        self.regs[0] |= 1;
                        self.pending =
                            Some((cx.time.saturating_add(micros(cx.hz, 1_000)), Command::Break));
                    }
                }
                1 => {
                    self.regs[1] &= !(bits & 4);
                    merge(&mut self.regs[1], mask & 2, bits);
                }
                2..=4 | 8 => merge(&mut self.regs[reg], mask, bits),
                5 => merge(
                    &mut self.regs[reg],
                    mask & cx.main_address_mask() & !31,
                    bits,
                ),
                6 => merge(&mut self.regs[reg], mask & ADDRESS_MASK, bits),
                7 if self.regs[7] & 1 == 0 && self.regs[0] & 1 == 0 => {
                    merge(&mut self.regs[7], mask & 7, bits);
                    if bits & 1 != 0 {
                        self.start(cx, cfg);
                    }
                }
                7 | 9 => {}
                _ => return false,
            }
            true
        })
    }

    fn positioning(&self, offset: u64, cx: &Context<'_>, cfg: &HardwareConfig) -> u64 {
        let time = positioning_us(
            self.last_read_end,
            offset,
            cfg.disc_seek_us,
            cfg.disc_bytes_per_second,
        );
        micros(cx.hz, time)
    }

    fn start(&mut self, cx: &Context<'_>, cfg: &HardwareConfig) {
        let (word, address, len) = (self.regs[2], self.regs[5], self.regs[6]);
        let mut offset = u64::from(self.regs[3]) * 4;
        let mut size = self.regs[4];
        let mut delay = micros(cx.hz, 1_000);
        let dma = |size| {
            self.regs[7] & 6 == 2 && len == size && cx.read_ram(address, size as usize).is_some()
        };
        let command = match word >> 24 {
            0x12 if dma(32) => Command::Inquiry { address },
            0x12 => Command::Error(PROTOCOL),
            0xa8 => {
                if word & 0xff == 0x40 {
                    offset = 0;
                    size = 32;
                }
                delay = (u64::from(size) * u64::from(cx.hz))
                    .div_ceil(u64::from(cfg.disc_bytes_per_second.max(1)));
                delay = delay.saturating_add(self.positioning(offset, cx, cfg));
                if dma(size) {
                    Command::Read {
                        offset,
                        address,
                        size,
                    }
                } else {
                    Command::Error(PROTOCOL)
                }
            }
            0xab => {
                delay = self.positioning(offset, cx, cfg);
                Command::Seek(offset)
            }
            0xe0 => Command::RequestError,
            0xe2 => Command::AudioStatus,
            0xe1 | 0xe3 | 0xe4 => Command::NoData,
            _ => Command::Error(0x0005_2000),
        };
        self.pending = Some((cx.time.saturating_add(delay), command));
    }

    pub fn service(&mut self, cx: &mut Context<'_>, present: bool) -> Option<ReadRequest> {
        if self.deadline() > cx.time {
            return None;
        }
        let (_, command) = self.pending.take()?;
        let drive_error = if self.regs[1] & 1 != 0 {
            Some(0x0102_3a00)
        } else if !present || self.disc_size.is_none() {
            Some(0x0302_3a00)
        } else {
            None
        };
        match command {
            Command::Read {
                offset,
                address,
                size,
            } => {
                if let Some(error) = drive_error {
                    self.fail(error);
                } else if offset + u64::from(size)
                    > self.disc_size.expect("read command has a mounted disc")
                {
                    self.fail(OUT_OF_RANGE);
                } else {
                    self.waiting = Some((offset, address, size));
                    return Some(ReadRequest {
                        offset,
                        address,
                        size,
                    });
                }
            }
            Command::Inquiry { address } => {
                let mut data = [0; 32];
                data[4..8].copy_from_slice(&0x2002_0402_u32.to_be_bytes());
                if cx.write_ram(address, &data) {
                    self.finish(Some((address, 32, cx.main_address_mask())));
                } else {
                    self.fail(PROTOCOL);
                }
            }
            Command::Seek(offset) => {
                if let Some(error) = drive_error {
                    self.fail(error);
                } else if offset >= self.disc_size.expect("read command has a mounted disc") {
                    self.fail(OUT_OF_RANGE);
                } else {
                    self.last_read_end = Some(offset);
                    self.finish(None);
                }
            }
            Command::RequestError => {
                self.regs[8] = std::mem::take(&mut self.error);
                self.finish(None);
            }
            Command::AudioStatus => {
                self.regs[8] = 0;
                self.finish(None);
            }
            Command::NoData => self.finish(None),
            Command::Break => {
                self.regs[0] = self.regs[0] & !1 | 0x40;
                self.regs[7] &= !1;
            }
            Command::Error(error) => self.fail(error),
        }
        None
    }

    pub fn waiting(&self) -> bool {
        self.waiting.is_some()
    }

    pub fn complete_read(&mut self, success: bool, cx: &Context<'_>) {
        if let Some((offset, address, size)) = self.waiting.take() {
            if success {
                self.last_read_end = Some(offset + u64::from(size));
                self.finish(Some((address, size, cx.main_address_mask())));
            } else {
                self.fail(OUT_OF_RANGE);
            }
        }
    }

    fn finish(&mut self, dma: Option<(u32, u32, u32)>) {
        if let Some((address, size, mask)) = dma {
            self.regs[5] = address.wrapping_add(size) & mask & !31;
            self.regs[6] = 0;
        }
        self.regs[7] &= !1;
        self.regs[0] |= 0x10;
    }

    fn fail(&mut self, error: u32) {
        self.error = error;
        self.regs[7] &= !1;
        self.regs[0] |= 4;
    }
}
