#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

const BYTES_PER_MBIT: usize = 131_072;
const SECTOR_SIZE: usize = 8_192;
const READ_BLOCK_MASK: usize = 0x1FF;
const PAGE_SIZE: usize = 128;
const PAGE_MASK: usize = 0x7F;
const SYSTEM_BLOCKS: u32 = 5;

const PROGRAM_US: u64 = 1_000;
const SECTOR_ERASE_US: u64 = 10_000;
const WHOLE_ERASE_US: u64 = 100_000;

const STATUS_IDLE: u8 = 0x41;
const STATUS_BUSY: u8 = 0xC0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

/// Usable blocks to megabits: 59→4, 123→8, 251→16, 507→32, 1019→64, 2043→128; other → None.
pub fn megabits(blocks: u32) -> Option<u32> {
    match blocks {
        59 => Some(4),
        123 => Some(8),
        251 => Some(16),
        507 => Some(32),
        1019 => Some(64),
        2043 => Some(128),
        _ => None,
    }
}

/// The 12-byte flash identifier of the spec for a slot and size.
pub fn flash_identifier(slot: Slot, megabits: u32) -> [u8; 12] {
    let slot_byte = match slot {
        Slot::A => b'A',
        Slot::B => b'B',
    };
    let hundreds = b'0' + ((megabits / 100) % 10) as u8;
    let tens = b'0' + ((megabits / 10) % 10) as u8;
    let ones = b'0' + (megabits % 10) as u8;
    [
        b'R', b'E', b'W', b'I', b'I', b'N', b'D', b'-', slot_byte, hundreds, tens, ones,
    ]
}

/// The checksum byte that configuration memory holds for an identifier.
pub fn identifier_checksum(identifier: &[u8; 12]) -> u8 {
    !identifier.iter().fold(0u8, |acc, &b| acc.wrapping_add(b))
}

/// The identifier that makes an existing image's serial valid, if the image has a supported size
/// and its header checksum is right.
pub fn identifier_of(image: &[u8]) -> Option<[u8; 12]> {
    megabits_of_len(image.len())?;
    let stored = (
        u16::from_be_bytes([image[0x1FC], image[0x1FD]]),
        u16::from_be_bytes([image[0x1FE], image[0x1FF]]),
    );
    if stored != checksum_pair(&image[0x000..0x1FC]) {
        return None;
    }

    let format_time = u64::from_be_bytes(image[0x0C..0x14].try_into().ok()?);
    let key = serial_keystream(format_time);
    let mut id = [0u8; 12];
    for i in 0..12 {
        id[i] = image[i].wrapping_sub(key[i]);
    }
    Some(id)
}

mod directory;
mod merge;
pub use directory::{DirectoryEntry, directory, edit_save, free_blocks};
pub use merge::{Diverged, Merged};

/// A freshly formatted image. None for an unsupported size.
pub fn format(identifier: &[u8; 12], megabits: u32) -> Option<Vec<u8>> {
    if !is_supported_megabits(megabits) {
        return None;
    }
    let mut image = vec![0xFFu8; (megabits as usize) * BYTES_PER_MBIT];

    // Block 0: Header (0x26..0x1FA, 0x1FA..0x1FC update counter 0xFFFF, 0x200..0x2000 stay 0xFF).
    let key = serial_keystream(0);
    for i in 0..12 {
        image[i] = identifier[i].wrapping_add(key[i]);
    }
    image[0x0C..0x22].fill(0x00);
    image[0x22..0x24].copy_from_slice(&(megabits as u16).to_be_bytes());
    image[0x24..0x26].fill(0x00);
    write_checksum_pair(&mut image, 0x1FC, 0x000..0x1FC);

    // Blocks 1 and 2: Directory.
    for (block, counter) in [(1usize, 0u16), (2usize, 1u16)] {
        let base = block * SECTOR_SIZE;
        image[base + 0x1FFA..base + 0x1FFC].copy_from_slice(&counter.to_be_bytes());
        write_checksum_pair(&mut image, base + 0x1FFC, base..base + 0x1FFC);
    }

    // Blocks 3 and 4: Allocation.
    let free_blocks = (megabits * 16 - SYSTEM_BLOCKS) as u16;
    for (block, counter) in [(3usize, 0u16), (4usize, 1u16)] {
        let base = block * SECTOR_SIZE;
        image[base..base + SECTOR_SIZE].fill(0x00);
        image[base + 4..base + 6].copy_from_slice(&counter.to_be_bytes());
        image[base + 6..base + 8].copy_from_slice(&free_blocks.to_be_bytes());
        image[base + 8..base + 10].copy_from_slice(&4u16.to_be_bytes());
        write_checksum_pair(&mut image, base, base + 4..base + SECTOR_SIZE);
    }

    Some(image)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    /// A state keeps it apart from the rest.
    #[serde(default, skip_serializing)]
    image: Vec<u8>,
    last_now: u64,
    #[serde(default = "microsecond_clock")]
    clock_hz: u32,
    irq_enabled: bool,
    irq_pending: bool,
    irq_raised: bool,
    changed: bool,
    counts: Vec<(u8, u64)>,
    selection: Option<Selection>,
    pending: Option<Pending>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Selection {
    cmd: Option<u8>,
    ignored: bool,
    step: u32,
    addr: [u8; 4],
    base: u32,
    offset: u16,
    buf: Vec<u8>,
    mask: [u64; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Pending {
    end: u64,
    kind: PendingKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum PendingKind {
    Program(u32, Vec<u8>, [u64; 2]),
    EraseSector(u32),
    EraseCard,
}

fn microsecond_clock() -> u32 {
    1_000_000
}

impl Card {
    pub fn new(image: Vec<u8>) -> Option<Card> {
        Self::new_clocked(image, microsecond_clock())
    }

    /// Construct a card whose timestamps use a guest cycle counter.
    pub fn new_clocked(image: Vec<u8>, clock_hz: u32) -> Option<Card> {
        megabits_of_len(image.len())?;
        Some(Card {
            image,
            last_now: 0,
            clock_hz,
            irq_enabled: false,
            irq_pending: false,
            irq_raised: false,
            changed: false,
            counts: Vec::new(),
            selection: None,
            pending: None,
        })
    }

    pub fn select(&mut self, now: u64) {
        self.poll(now);
        self.selection = Some(Selection::default());
    }

    pub fn deselect(&mut self, now: u64) {
        let eff_now = self.poll(now);
        let Some(sel) = self.selection.take() else {
            return;
        };
        if sel.ignored {
            return;
        }
        let started = match sel.cmd {
            Some(0xF2) if sel.mask != [0, 0] => Some((
                PROGRAM_US,
                PendingKind::Program(sel.base, sel.buf, sel.mask),
            )),
            Some(0xF1) if sel.step >= 2 => {
                let sector = decode_sector([sel.addr[0], sel.addr[1]], self.image.len()) as u32;
                Some((SECTOR_ERASE_US, PendingKind::EraseSector(sector)))
            }
            Some(0xF4) if sel.step >= 2 => Some((WHOLE_ERASE_US, PendingKind::EraseCard)),
            _ => None,
        };
        if let Some((dur, kind)) = started {
            self.pending = Some(Pending {
                end: eff_now.saturating_add((dur * u64::from(self.clock_hz)).div_ceil(1_000_000)),
                kind,
            });
        }
    }

    /// One byte each way while selected. 0xFF and no effect while not selected.
    pub fn exchange(&mut self, now: u64, byte: u8) -> u8 {
        self.poll(now);
        let Some(mut sel) = self.selection.take() else {
            return 0xFF;
        };

        let out = if sel.cmd.is_none() {
            self.record_command(byte);
            sel.cmd = Some(byte);
            if self.pending.is_some() && !matches!(byte, 0x00 | 0x83) {
                sel.ignored = true;
            } else if byte == 0x89 {
                self.irq_pending = false;
                sel.ignored = true;
            }
            0xFF
        } else if sel.ignored {
            0xFF
        } else {
            let step = sel.step;
            sel.step = sel.step.saturating_add(1);
            self.exchange_payload(&mut sel, step, byte)
        };

        self.selection = Some(sel);
        out
    }

    /// The time the running erase or program ends, if one is running.
    pub fn busy_until(&self) -> Option<u64> {
        self.pending.as_ref().map(|op| op.end)
    }

    /// Lets a finished operation take effect; returns true if the card raises its interrupt now.
    pub fn advance(&mut self, now: u64) -> bool {
        self.poll(now);
        core::mem::take(&mut self.irq_raised)
    }

    pub fn interrupt_pending(&self) -> bool {
        self.irq_pending
    }

    /// Puts back the image a state kept apart.
    pub fn restore_image(&mut self, image: Vec<u8>) {
        self.image = image;
    }

    pub fn image(&self) -> &[u8] {
        &self.image
    }

    pub fn changed(&mut self) -> bool {
        core::mem::take(&mut self.changed)
    }

    pub fn is_changed(&self) -> bool {
        self.changed
    }

    pub fn valid_state(&self, hz: u32, time: u64) -> bool {
        self.clock_hz == hz
            && self.last_now <= time
            && megabits_of_len(self.image.len()).is_some()
            && self.selection.as_ref().is_none_or(|selection| {
                selection.offset <= READ_BLOCK_MASK as u16
                    && (selection.cmd != Some(0xf2) || selection.offset <= PAGE_MASK as u16)
                    && (selection.buf.is_empty() || selection.buf.len() == PAGE_SIZE)
            })
    }

    pub fn counts(&self) -> &[(u8, u64)] {
        &self.counts
    }

    fn exchange_payload(&mut self, sel: &mut Selection, step: u32, byte: u8) -> u8 {
        match sel.cmd.unwrap_or(0xFF) {
            0x00 if (1..=4).contains(&step) => {
                ((self.image.len() / BYTES_PER_MBIT) as u32).to_be_bytes()[(step - 1) as usize]
            }
            0x83 if step >= 1 => {
                if self.pending.is_some() {
                    STATUS_BUSY
                } else {
                    STATUS_IDLE
                }
            }
            0x85 if matches!(step, 1 | 2) => 0x00,
            0x81 if step == 0 => {
                self.irq_enabled = byte & 1 != 0;
                if !self.irq_enabled {
                    self.irq_pending = false;
                }
                0xFF
            }
            0x52 => match step {
                0..=3 => {
                    sel.addr[step as usize] = byte;
                    if step == 3 {
                        let a = decode_addr(sel.addr, self.image.len());
                        sel.base = (a & !READ_BLOCK_MASK) as u32;
                        sel.offset = (a & READ_BLOCK_MASK) as u16;
                    }
                    0xFF
                }
                4..=7 => 0xFF,
                _ => {
                    let idx = (sel.base as usize).saturating_add(usize::from(sel.offset));
                    sel.offset = (sel.offset + 1) & (READ_BLOCK_MASK as u16);
                    self.image.get(idx).copied().unwrap_or(0xFF)
                }
            },
            0xF1 => {
                if step < 2 {
                    sel.addr[step as usize] = byte;
                }
                0xFF
            }
            0xF2 => {
                if step < 4 {
                    sel.addr[step as usize] = byte;
                    if step == 3 {
                        let a = decode_addr(sel.addr, self.image.len());
                        sel.base = (a & !PAGE_MASK) as u32;
                        sel.offset = (a & PAGE_MASK) as u16;
                    }
                } else if step < 4 + PAGE_SIZE as u32 {
                    if sel.buf.is_empty() {
                        sel.buf.resize(PAGE_SIZE, 0);
                    }
                    let idx = usize::from(sel.offset);
                    sel.buf[idx] = byte;
                    sel.mask[idx >> 6] |= 1u64 << (idx & 63);
                    sel.offset = (sel.offset + 1) & (PAGE_MASK as u16);
                }
                0xFF
            }
            _ => 0xFF,
        }
    }

    fn poll(&mut self, now: u64) -> u64 {
        let eff_now = now.max(self.last_now);
        self.last_now = eff_now;
        if let Some(op) = self.pending.take_if(|op| eff_now >= op.end) {
            self.finish_op(op.kind);
        }
        eff_now
    }

    fn finish_op(&mut self, kind: PendingKind) {
        match kind {
            PendingKind::Program(page_base, buf, mask) => {
                let base = page_base as usize;
                for (i, &byte) in buf.iter().enumerate().take(PAGE_SIZE) {
                    if (mask[i >> 6] >> (i & 63)) & 1 != 0
                        && let Some(slot) = self.image.get_mut(base + i)
                    {
                        self.changed |= *slot != byte;
                        *slot = byte;
                    }
                }
            }
            PendingKind::EraseSector(sector_base) => {
                let start = sector_base as usize;
                let end = start.saturating_add(SECTOR_SIZE).min(self.image.len());
                if start < end {
                    let sector = &mut self.image[start..end];
                    self.changed |= sector.iter().any(|&byte| byte != 0xff);
                    sector.fill(0xff);
                }
            }
            PendingKind::EraseCard => {
                self.changed |= self.image.iter().any(|&byte| byte != 0xff);
                self.image.fill(0xff);
            }
        }
        if self.irq_enabled {
            self.irq_pending = true;
            self.irq_raised = true;
        }
    }

    fn record_command(&mut self, cmd: u8) {
        if let Some((_, count)) = self.counts.iter_mut().find(|(c, _)| *c == cmd) {
            *count = count.saturating_add(1);
        } else {
            self.counts.push((cmd, 1));
        }
    }
}

fn is_supported_megabits(megabits: u32) -> bool {
    matches!(megabits, 4 | 8 | 16 | 32 | 64 | 128)
}

fn megabits_of_len(len: usize) -> Option<u32> {
    if !len.is_multiple_of(BYTES_PER_MBIT) {
        return None;
    }
    let mbits = u32::try_from(len / BYTES_PER_MBIT).ok()?;
    is_supported_megabits(mbits).then_some(mbits)
}

fn checksum_pair(data: &[u8]) -> (u16, u16) {
    let mut sum = 0u16;
    let mut inv = 0u16;
    for &[hi, lo] in data.as_chunks::<2>().0 {
        let word = u16::from_be_bytes([hi, lo]);
        sum = sum.wrapping_add(word);
        inv = inv.wrapping_add(!word);
    }
    (
        if sum == 0xFFFF { 0 } else { sum },
        if inv == 0xFFFF { 0 } else { inv },
    )
}

fn write_checksum_pair(image: &mut [u8], dest: usize, range: core::ops::Range<usize>) {
    let (sum, inv) = checksum_pair(&image[range]);
    image[dest..dest + 2].copy_from_slice(&sum.to_be_bytes());
    image[dest + 2..dest + 4].copy_from_slice(&inv.to_be_bytes());
}

fn serial_keystream(format_time: u64) -> [u8; 12] {
    let mut out = [0u8; 12];
    let mut r = format_time;
    for slot in &mut out {
        r = r.wrapping_mul(1_103_515_245).wrapping_add(12_345) >> 16;
        *slot = r as u8;
        r = (r.wrapping_mul(1_103_515_245).wrapping_add(12_345) >> 16) & 0x7FFF;
    }
    out
}

fn decode_addr(bytes: [u8; 4], image_len: usize) -> usize {
    if image_len == 0 {
        return 0;
    }
    let a = (usize::from(bytes[0] & 0x7F) << 17)
        | (usize::from(bytes[1]) << 9)
        | (usize::from(bytes[2] & 0x03) << 7)
        | usize::from(bytes[3] & 0x7F);
    a % image_len
}

fn decode_sector(bytes: [u8; 2], image_len: usize) -> usize {
    if image_len == 0 {
        return 0;
    }
    let a = (usize::from(bytes[0] & 0x7F) << 17) | (usize::from(bytes[1]) << 9);
    (a & !0x1FFF) % image_len
}
