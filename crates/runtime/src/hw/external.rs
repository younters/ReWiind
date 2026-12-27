use super::{Context, ExternalSignals, HardwareConfig, merge, read_word, write_word};
use alchemii_card::{Card, Slot, identifier_checksum, identifier_of};
use serde::{Deserialize, Serialize};

mod ipl_font;
mod ipl_glyphs;

const IRQ: u32 = 0x80a;
const ADDRESS_MASK: u32 = 0x03ff_ffe0;

#[derive(Default, Serialize, Deserialize)]
struct Channel {
    regs: [u32; 5],
    command: [u8; 4],
    received: usize,
    cursor: usize,
    clock_latch: Option<[u8; 4]>,
    clock_write: [u8; 4],
    interrupt_pin: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct External {
    channels: [Channel; 3],
    #[serde(default)]
    cards: [Option<Card>; 2],
    sram: Vec<u8>,
    rom: Vec<u8>,
    clock: u32,
    clock_time: u64,
    line: Vec<u8>,
}

impl External {
    pub fn valid_state(&self, time: u64, hz: u32) -> bool {
        self.sram.len() == 64
            && self.clock_time <= time
            && self
                .cards
                .iter()
                .flatten()
                .all(|card| card.valid_state(hz, time))
    }
    pub fn new(cfg: &HardwareConfig, rom: Vec<u8>) -> Self {
        let mut sram = vec![0; 64];
        sram[12..16].copy_from_slice(&cfg.clock_bias.to_be_bytes());
        sram[16] = cfg.display_offset as u8;
        sram[17] = cfg.boot_flags;
        sram[18] = cfg.language;
        sram[19] =
            (cfg.video_mode & 3) | (u8::from(cfg.stereo) << 2) | (u8::from(cfg.progressive) << 7);
        let (sum, inverse) =
            sram[12..20]
                .as_chunks::<2>()
                .0
                .iter()
                .fold((0u16, 0u16), |(sum, inverse), bytes| {
                    let word = u16::from_be_bytes(*bytes);
                    (sum.wrapping_add(word), inverse.wrapping_add(!word))
                });
        sram[..2].copy_from_slice(&sum.to_be_bytes());
        sram[2..4].copy_from_slice(&inverse.to_be_bytes());
        Self {
            channels: Default::default(),
            cards: Default::default(),
            sram,
            rom,
            clock: cfg.clock_start,
            clock_time: 0,
            line: Vec::new(),
        }
    }

    pub fn insert_card(&mut self, slot: Slot, image: Vec<u8>, hz: u32) -> Result<(), String> {
        let identifier = identifier_of(&image);
        let card = Card::new_clocked(image, hz).ok_or("unsupported memory card image size")?;
        let index = match slot {
            Slot::A => 0,
            Slot::B => 1,
        };
        if let Some(identifier) = identifier {
            let start = 0x14 + index * 12;
            self.sram[start..start + 12].copy_from_slice(&identifier);
            self.sram[0x3a + index] = identifier_checksum(&identifier);
        }
        self.cards[index] = Some(card);
        self.channels[index].regs[0] |= 0x1000;
        Ok(())
    }

    pub fn restore_card_image(&mut self, slot: usize, image: Vec<u8>) {
        if let Some(card) = &mut self.cards[slot] {
            card.restore_image(image);
        }
    }

    pub fn cards(&self) -> &[Option<Card>; 2] {
        &self.cards
    }

    #[cfg(feature = "desktop")]
    pub fn cards_mut(&mut self) -> &mut [Option<Card>; 2] {
        &mut self.cards
    }

    pub fn card_deadline(&self) -> u64 {
        self.cards
            .iter()
            .flatten()
            .filter_map(Card::busy_until)
            .min()
            .unwrap_or(u64::MAX)
    }

    pub fn advance_cards(&mut self, time: u64) {
        for (channel, card) in self.channels.iter_mut().zip(&mut self.cards) {
            if card.as_mut().is_some_and(|card| card.advance(time)) {
                channel.regs[0] |= 2;
            }
        }
    }

    pub fn signals(&mut self, signals: ExternalSignals) {
        for (channel, level) in self.channels.iter_mut().zip(signals.interrupt) {
            if level && !channel.interrupt_pin {
                channel.regs[0] |= 2;
            }
            channel.interrupt_pin = level;
        }
        let channel = &mut self.channels[2];
        if signals.expansion_present != (channel.regs[0] & 0x1000 != 0) {
            channel.regs[0] = (channel.regs[0] ^ 0x1000) | 0x800;
        }
    }

    pub fn interrupt(&self) -> bool {
        self.channels
            .iter()
            .any(|ch| ch.regs[0] & (ch.regs[0] << 1) & IRQ != 0)
    }

    pub fn read(&self, offset: u32, width: u8) -> Option<u32> {
        read_word(offset, width, |reg| {
            self.channels.get(reg / 5).map(|ch| ch.regs[reg % 5])
        })
    }

    pub fn write(&mut self, offset: u32, width: u8, value: u32, cx: &mut Context<'_>) -> bool {
        write_word(offset, width, value, |reg, mask, bits| {
            let index = reg / 5;
            let Some(ch) = self.channels.get_mut(index) else {
                return false;
            };
            match reg % 5 {
                0 => {
                    let old = ch.regs[0];
                    ch.regs[0] &= !(bits & IRQ);
                    merge(&mut ch.regs[0], mask & 0x07f5, bits);
                    if index == 0 {
                        ch.regs[0] |= bits & 0x2000;
                    }
                    if (old ^ ch.regs[0]) & 0x380 != 0 {
                        if let Some(card) = self.cards.get_mut(index).and_then(Option::as_mut) {
                            let now = cx.time;
                            if old & 0x380 == 0x80 {
                                card.deselect(now);
                            }
                            if ch.regs[0] & 0x380 == 0x80 {
                                card.select(now);
                            }
                        }
                        ch.received = 0;
                        ch.cursor = 0;
                        ch.clock_latch = None;
                    }
                }
                1 => merge(&mut ch.regs[1], mask & cx.main_address_mask() & !31, bits),
                2 => merge(&mut ch.regs[reg % 5], mask & ADDRESS_MASK, bits),
                3 => {
                    merge(&mut ch.regs[3], mask & 0x3e, bits);
                    if bits & 1 != 0 {
                        self.transfer(index, cx);
                    }
                }
                4 => merge(&mut ch.regs[4], mask, bits),
                _ => unreachable!(),
            }
            true
        })
    }

    fn transfer(&mut self, index: usize, cx: &mut Context<'_>) {
        let [param, address, len, control, immediate] = self.channels[index].regs;
        let length = ((control >> 4) & 3) as usize + 1;
        let dma = control & 2 != 0;
        let send = matches!(control >> 2 & 3, 1 | 2);
        let receive = matches!(control >> 2 & 3, 0 | 2);
        let selected = index == 0 && param & 0x380 == 0x100;
        let card_selected =
            param & 0x380 == 0x80 && self.cards.get(index).is_some_and(Option::is_some);
        if card_selected {
            let card = self.cards[index]
                .as_mut()
                .expect("selected EXI slot contains a card");
            let now = cx.time;
            if dma {
                if send && !receive {
                    if let Some(bytes) = cx.read_dma_ram(address, len as usize) {
                        for &byte in bytes {
                            card.exchange(now, byte);
                        }
                    }
                } else if receive
                    && !send
                    && let Some(bytes) = cx.dma_slice(address, len as usize)
                {
                    for byte in bytes {
                        *byte = card.exchange(now, 0xff);
                    }
                }
            } else {
                let mut bytes = immediate.to_be_bytes();
                for byte in &mut bytes[..length] {
                    let input = if send { *byte } else { 0xff };
                    let output = card.exchange(now, input);
                    if receive {
                        *byte = output;
                    }
                }
                self.channels[index].regs[4] = u32::from_be_bytes(bytes);
            }
            self.advance_cards(cx.time);
        } else if dma {
            if control & 0xc != 8
                && let Some(bytes) = cx.read_dma_ram(address, len as usize)
            {
                if send && selected {
                    let data = bytes.to_vec();
                    self.send(index, &data, cx);
                } else if receive {
                    let data = self.receive(index, len as usize, selected, cx);
                    cx.write_ram(address, &data);
                }
            }
        } else {
            if send && selected {
                self.send(index, &immediate.to_be_bytes()[..length], cx);
            }
            if receive {
                let bytes = self.receive(index, length, selected, cx);
                let mut result = immediate.to_be_bytes();
                result[..length].copy_from_slice(&bytes);
                self.channels[index].regs[4] = u32::from_be_bytes(result);
            }
        }
        self.channels[index].regs[0] |= 8;
    }

    fn send(&mut self, index: usize, bytes: &[u8], cx: &mut Context<'_>) {
        let channel = &mut self.channels[index];
        for &byte in bytes {
            if channel.received < 4 {
                channel.command[channel.received] = byte;
                channel.received += 1;
                continue;
            }
            let command = u32::from_be_bytes(channel.command);
            match command {
                0xa000_0100 if channel.cursor < self.sram.len() => self.sram[channel.cursor] = byte,
                0xa000_0000 if channel.cursor < 4 => {
                    channel.clock_write[channel.cursor] = byte;
                    if channel.cursor == 3 {
                        self.clock = u32::from_be_bytes(channel.clock_write);
                        self.clock_time = cx.time;
                    }
                }
                0xa001_0000 => {
                    if byte == b'\r' {
                        cx.host.log(&String::from_utf8_lossy(&self.line));
                        self.line.clear();
                    } else {
                        self.line.push(byte);
                    }
                }
                _ => {}
            }
            channel.cursor = channel.cursor.saturating_add(1);
        }
    }

    fn receive(
        &mut self,
        index: usize,
        length: usize,
        selected: bool,
        cx: &Context<'_>,
    ) -> Vec<u8> {
        let channel = &mut self.channels[index];
        if !selected {
            return vec![255; length];
        }
        let command = u32::from_be_bytes(channel.command);
        if command < (ipl_font::ROM_END as u32) << 6 {
            let offset = ((command >> 6) as usize).saturating_add(channel.cursor);
            channel.cursor = channel.cursor.saturating_add(length);
            let mut bytes = vec![0; length];
            if self.rom.is_empty() {
                ipl_font::read(offset, &mut bytes);
            } else if offset < ipl_font::ROM_END {
                let end = offset
                    .saturating_add(length)
                    .min(ipl_font::ROM_END)
                    .min(self.rom.len());
                if offset < end {
                    bytes[..end - offset].copy_from_slice(&self.rom[offset..end]);
                }
            }
            return bytes;
        }
        (0..length)
            .map(|_| {
                let cursor = channel.cursor;
                channel.cursor = cursor.saturating_add(1);
                match command {
                    0x2000_0000 => {
                        let clock = channel.clock_latch.get_or_insert_with(|| {
                            self.clock
                                .wrapping_add(
                                    ((cx.time - self.clock_time) / u64::from(cx.hz)) as u32,
                                )
                                .to_be_bytes()
                        });
                        clock.get(cursor).copied().unwrap_or(0)
                    }
                    0x2000_0100 => self.sram.get(cursor).copied().unwrap_or(0),
                    _ => 0,
                }
            })
            .collect()
    }
}
