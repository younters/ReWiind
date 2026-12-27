#![forbid(unsafe_code)]

mod encode;
mod key;

pub use key::{KEY_BLOCK_SHA256, KeyBlock};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    Standard,
    Motion,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    #[default]
    None,
    Nunchuk,
    Classic,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Input {
    #[serde(with = "float_bits")]
    pub stick: [f32; 2],
    #[serde(with = "float_bits")]
    pub acceleration: [f32; 3],
    pub nunchuk_buttons: u8,
    #[serde(with = "float_bits")]
    pub left: [f32; 2],
    #[serde(with = "float_bits")]
    pub right: [f32; 2],
    #[serde(with = "float_bits")]
    pub triggers: [f32; 2],
    pub classic_buttons: u16,
    #[serde(with = "float_bits")]
    pub rates: [f32; 3],
}

impl Default for Input {
    fn default() -> Self {
        Self {
            stick: [0.0; 2],
            acceleration: [0.0, 0.0, 1.0],
            nunchuk_buttons: 0,
            left: [0.0; 2],
            right: [0.0; 2],
            triggers: [0.0; 2],
            classic_buttons: 0,
            rates: [0.0; 3],
        }
    }
}

pub struct ClassicButtons;

impl ClassicButtons {
    pub const RIGHT: u16 = 1 << 15;
    pub const DOWN: u16 = 1 << 14;
    pub const LEFT_CLICK: u16 = 1 << 13;
    pub const MINUS: u16 = 1 << 12;
    pub const HOME: u16 = 1 << 11;
    pub const PLUS: u16 = 1 << 10;
    pub const RIGHT_CLICK: u16 = 1 << 9;
    pub const ZL: u16 = 1 << 7;
    pub const B: u16 = 1 << 6;
    pub const Y: u16 = 1 << 5;
    pub const A: u16 = 1 << 4;
    pub const X: u16 = 1 << 3;
    pub const ZR: u16 = 1 << 2;
    pub const LEFT: u16 = 1 << 1;
    pub const UP: u16 = 1 << 0;
}

pub type Tables = ([u8; 8], [u8; 8]);
pub type KeySource<'a> = &'a dyn Fn(&[u8; 16]) -> Option<Tables>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum InitState {
    Off,
    Plain,
    Keyed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PlainExt {
    state: InitState,
    expecting_key: bool,
    key_buf: [u8; 16],
    active_key: [u8; 16],
    #[serde(default = "complete_key_mask")]
    key_written: u16,
    classic_format: u8,
    #[serde(with = "register_bytes")]
    regs: [u8; 256],
}

fn complete_key_mask() -> u16 {
    u16::MAX
}

impl PlainExt {
    fn fresh() -> Self {
        Self {
            state: InitState::Off,
            expecting_key: false,
            key_buf: [0; 16],
            active_key: [0; 16],
            key_written: 0,
            classic_format: 1,
            regs: [0xFF; 256],
        }
    }

    fn sample(&self, kind: Kind, input: &Input) -> ([u8; 9], usize) {
        let mut buf = [0xFF; 9];
        let len = match kind {
            Kind::None => 0,
            Kind::Nunchuk => 6,
            Kind::Classic => match self.classic_format {
                2 => 9,
                3 => 8,
                _ => 6,
            },
        };
        if self.state != InitState::Off {
            match (kind, self.classic_format) {
                (Kind::Nunchuk, _) => buf[..6].copy_from_slice(&encode::nunchuk(input)),
                (Kind::Classic, 2) => buf[..9].copy_from_slice(&encode::classic_format2(input)),
                (Kind::Classic, 3) => buf[..8].copy_from_slice(&encode::classic_format3(input)),
                (Kind::Classic, _) => buf[..6].copy_from_slice(&encode::classic_format1(input)),
                (Kind::None, _) => {}
            }
        }
        (buf, len)
    }

    fn read_byte(&self, kind: Kind, addr: u8, sample: &[u8; 9], sample_len: usize) -> u8 {
        if let Some(idx) = data_index(addr, sample_len) {
            return sample[idx];
        }
        match addr {
            0x20..=0x3F => match kind {
                Kind::Nunchuk => encode::NUNCHUK_CAL[usize::from(addr & 0x0F)],
                Kind::Classic => encode::CLASSIC_CAL[usize::from(addr & 0x0F)],
                Kind::None => 0xFF,
            },
            0xFA..=0xFF => {
                let id = match (self.state, kind) {
                    (InitState::Off, _) | (_, Kind::None) => [0xFF; 6],
                    (_, Kind::Nunchuk) => [0x00, 0x00, 0xA4, 0x20, 0x00, 0x00],
                    (_, Kind::Classic) => [0x00, 0x00, 0xA4, 0x20, self.classic_format, 0x01],
                };
                id[usize::from(addr - 0xFA)]
            }
            _ => self.regs[usize::from(addr)],
        }
    }

    fn write_byte(&mut self, kind: Kind, addr: u8, val: u8) {
        if addr >= 0xFA {
            if kind == Kind::Classic && addr == 0xFE && matches!(val, 1..=3) {
                self.classic_format = val;
            }
            return;
        }
        self.regs[usize::from(addr)] = val;
        match addr {
            0xF0 if val == 0x55 => {
                self.state = InitState::Plain;
                self.expecting_key = false;
            }
            0xF0 if val == 0xAA => {
                self.expecting_key = true;
                self.key_buf = [0; 16];
                self.key_written = 0;
            }
            0x40..=0x4F if self.state == InitState::Off || self.expecting_key => {
                self.expecting_key = true;
                self.key_buf[usize::from(addr - 0x40)] = val;
                self.key_written |= 1 << (addr - 0x40);
                self.active_key = self.key_buf;
                self.state = InitState::Keyed;
            }
            _ => {}
        }
    }
}

const ACTIVATION_US: u64 = 20_000;
const CHALLENGE_FIRST_US: u64 = 500_000;
const CHALLENGE_SECOND_ZERO_US: u64 = 30_000;
const CHALLENGE_SECOND_NONZERO_US: u64 = 500_000;

const CHALLENGE_X: [u8; 64] = [
    0x10, 0xaa, 0xbc, 0x48, 0x37, 0x0d, 0xdf, 0xbc, 0x33, 0xa5, 0xcd, 0xf1, 0x40, 0x85, 0x57, 0x9f,
    0x78, 0x6c, 0x44, 0x3c, 0xd4, 0xd6, 0x29, 0x5f, 0x61, 0xe3, 0xae, 0xff, 0x17, 0x5e, 0x2c, 0xfd,
    0xe7, 0xc7, 0x50, 0xa4, 0x98, 0xf5, 0x05, 0xab, 0x8e, 0x9e, 0x51, 0xe3, 0xc5, 0x92, 0x71, 0x46,
    0x2b, 0xe8, 0x7a, 0xfa, 0xbc, 0x40, 0x49, 0x4f, 0x96, 0x19, 0x06, 0xac, 0x31, 0x19, 0x00, 0x00,
];

const CHALLENGE_Y0: [u8; 64] = [
    0x44, 0x43, 0x42, 0x41, 0x2d, 0x36, 0x32, 0x30, 0x32, 0x2d, 0x45, 0x47, 0x4e, 0x45, 0x4c, 0x4c,
    0x41, 0x48, 0x43, 0x2d, 0x50, 0x4d, 0x2d, 0x45, 0x53, 0x49, 0x4f, 0x50, 0x52, 0x4f, 0x50, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

const CHALLENGE_Y1: [u8; 64] = [
    0x6d, 0xae, 0x7a, 0x4e, 0x6a, 0x86, 0x53, 0x50, 0xa8, 0x18, 0xeb, 0x97, 0xe1, 0x26, 0x28, 0x51,
    0x6d, 0xb9, 0x23, 0x13, 0xc3, 0xb7, 0x89, 0xc7, 0x92, 0x5e, 0x21, 0x30, 0x02, 0x92, 0x48, 0x5b,
    0xf8, 0xac, 0x0c, 0xb6, 0xd5, 0x87, 0xe0, 0x4b, 0xf5, 0x2f, 0xf4, 0xa8, 0xa3, 0x27, 0xff, 0xfe,
    0xa0, 0x97, 0x48, 0x6d, 0x13, 0x6b, 0x2d, 0x65, 0x62, 0xcd, 0xdc, 0x7a, 0x83, 0x08, 0x02, 0x2e,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PendingActivation {
    mode: u8,
    deadline: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum SecondAnswer {
    Zero,
    Other,
}

fn zero_answer() -> [u8; 64] {
    [0; 64]
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Challenge {
    #[serde(default)]
    stage: u8,
    #[serde(default)]
    deadline: Option<u64>,
    #[serde(default)]
    second: Option<SecondAnswer>,
    #[serde(default = "zero_answer", with = "answer_bytes")]
    bytes: [u8; 64],
}

impl Default for Challenge {
    fn default() -> Self {
        Self {
            stage: 0,
            deadline: None,
            second: None,
            bytes: zero_answer(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct MotionPlus {
    init: bool,
    active_mode: Option<u8>,
    inactive_mode: u8,
    next_ext: bool,
    last_sample: Option<[u8; 6]>,
    #[serde(with = "register_bytes")]
    regs: [u8; 256],
    #[serde(default)]
    pending: Option<PendingActivation>,
    #[serde(default)]
    challenge: Challenge,
}

impl Challenge {
    fn start(&mut self, deadline: u64) {
        self.stage = 0x02;
        self.deadline = Some(deadline);
        self.second = None;
    }

    fn cancel(&mut self) {
        self.deadline = None;
        self.second = None;
    }

    fn select_second(&mut self, value: u8, deadline: u64) {
        self.stage = 0x14;
        self.second = Some(if value == 0 {
            SecondAnswer::Zero
        } else {
            SecondAnswer::Other
        });
        self.deadline = Some(deadline);
    }

    fn complete(&mut self) {
        match self.stage {
            0x02 => {
                self.stage = 0x0E;
                self.bytes = CHALLENGE_X;
            }
            0x14 => {
                self.stage = 0x1A;
                self.bytes = match self.second {
                    Some(SecondAnswer::Zero) => CHALLENGE_Y0,
                    _ => CHALLENGE_Y1,
                };
                self.second = None;
            }
            _ => {}
        }
        self.deadline = None;
    }
}

impl MotionPlus {
    fn fresh() -> Self {
        Self {
            init: false,
            active_mode: None,
            inactive_mode: 0x00,
            next_ext: false,
            last_sample: None,
            regs: [0xFF; 256],
            pending: None,
            challenge: Challenge::default(),
        }
    }

    fn read_byte(&self, addr: u8, active: Option<(u8, &Input, bool)>) -> u8 {
        match (addr, active) {
            (0x08..=0x0D, Some((_, input, ext))) => {
                let sample = self
                    .last_sample
                    .unwrap_or_else(|| encode::motion_plus(input, ext));
                sample[usize::from(addr - 0x08)]
            }
            (0x20..=0x3F, _) => encode::MOTION_CAL[usize::from(addr - 0x20)],
            (0x50..=0x8F, Some(_)) => self.challenge.bytes[usize::from(addr - 0x50)],
            (0xF7, _) => self.challenge.stage,
            (0xFA..=0xFF, Some((mode, _, _))) => {
                [0x00, 0x00, 0xA4, 0x20, mode, 0x05][usize::from(addr - 0xFA)]
            }
            (0xFA..=0xFF, None) => {
                [0x00, 0x00, 0xA6, 0x20, self.inactive_mode, 0x05][usize::from(addr - 0xFA)]
            }
            _ => self.regs[usize::from(addr)],
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct EventQueue {
    items: [bool; 8],
    len: u8,
}

impl EventQueue {
    fn push(&mut self, ext_present: bool) {
        let len = usize::from(self.len);
        if len == 8 {
            self.items.copy_within(1..8, 0);
            self.items[7] = ext_present;
        } else {
            self.items[len] = ext_present;
            self.len += 1;
        }
    }

    fn pop(&mut self) -> Option<bool> {
        let len = usize::from(self.len);
        if len == 0 {
            return None;
        }
        let oldest = self.items[0];
        self.items.copy_within(1..len, 0);
        self.items[len - 1] = false;
        self.len -= 1;
        Some(oldest)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Port {
    kind: Kind,
    motion_plus: bool,
    input: Input,
    ext: PlainExt,
    mp: MotionPlus,
    events: EventQueue,
    unknown_keys: u64,
    #[serde(default)]
    now: u64,
    #[serde(default = "default_tick_rate")]
    ticks_per_second: u64,
}

fn default_tick_rate() -> u64 {
    1_000_000
}

impl Default for Port {
    fn default() -> Self {
        Self::new()
    }
}

impl Port {
    pub fn new() -> Port {
        Port {
            kind: Kind::None,
            motion_plus: false,
            input: Input::default(),
            ext: PlainExt::fresh(),
            mp: MotionPlus::fresh(),
            events: EventQueue::default(),
            unknown_keys: 0,
            now: 0,
            ticks_per_second: default_tick_rate(),
        }
    }

    fn micros_to_ticks(&self, micros: u64) -> u64 {
        let ticks = u128::from(micros) * u128::from(self.ticks_per_second.max(1));
        ticks.div_ceil(1_000_000).min(u128::from(u64::MAX)) as u64
    }

    pub fn advance(&mut self, micros: u64) {
        let target = self.now.saturating_add(self.micros_to_ticks(micros));
        self.advance_to(target);
    }

    pub fn set_time(&mut self, now_us: u64) {
        let target = (u128::from(now_us) * u128::from(self.ticks_per_second.max(1)) / 1_000_000)
            .min(u128::from(u64::MAX)) as u64;
        self.advance_to(target);
    }

    pub fn set_time_ticks(&mut self, now_ticks: u64, ticks_per_second: u32) {
        let rate = u64::from(ticks_per_second);
        if rate == 0 {
            return;
        }
        if self.ticks_per_second != rate {
            let old = self.ticks_per_second.max(1);
            let scale = |t: u64| -> u64 {
                (u128::from(t) * u128::from(rate))
                    .div_ceil(u128::from(old))
                    .min(u128::from(u64::MAX)) as u64
            };
            if let Some(pending) = &mut self.mp.pending {
                pending.deadline = scale(pending.deadline);
            }
            if let Some(deadline) = &mut self.mp.challenge.deadline {
                *deadline = scale(*deadline);
            }
            self.now = scale(self.now);
            self.ticks_per_second = rate;
        }
        self.advance_to(now_ticks);
    }

    pub fn next_deadline(&self) -> Option<u64> {
        [
            self.mp.pending.as_ref().map(|pending| pending.deadline),
            self.mp.challenge.deadline,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn advance_to(&mut self, target: u64) {
        let target = target.max(self.now);
        while let Some(due) = self.next_deadline() {
            if due > target {
                break;
            }
            self.now = self.now.max(due);
            if self
                .mp
                .pending
                .as_ref()
                .is_some_and(|pending| pending.deadline == due)
            {
                let pending = self
                    .mp
                    .pending
                    .take()
                    .expect("deadline has pending activation");
                self.mp.active_mode = Some(pending.mode);
                self.mp.next_ext = false;
                self.mp.last_sample = None;
                let next = self
                    .now
                    .saturating_add(self.micros_to_ticks(CHALLENGE_FIRST_US));
                self.mp.challenge.start(next);
                self.events.push(true);
            } else if self.mp.challenge.deadline == Some(due) {
                self.mp.challenge.complete();
            } else {
                break;
            }
        }
        self.now = target;
    }

    pub fn cancel_pending_activation(&mut self) {
        self.mp.pending = None;
    }

    pub fn activation_pending(&self) -> bool {
        self.mp.pending.is_some()
    }

    pub fn plug(&mut self, kind: Kind, motion_plus: bool) {
        if kind == self.kind && motion_plus == self.motion_plus {
            return;
        }
        let was_present = self.present();
        self.mp.inactive_mode = 0;
        self.kind = kind;
        self.ext = PlainExt::fresh();
        if motion_plus != self.motion_plus {
            self.motion_plus = motion_plus;
            self.mp = MotionPlus::fresh();
        } else if self.mp_active_mode().is_some() {
            self.mp.next_ext = false;
            return;
        }
        // An inactive MotionPlus alone is found by polling the motion block (03d §3).
        let present = self.present();
        if was_present || present {
            self.events.push(present);
        }
    }

    /// What is plugged in: the extension and whether a MotionPlus sits between it and the Remote.
    pub fn plugged(&self) -> (Kind, bool) {
        (self.kind, self.motion_plus)
    }

    pub fn set_input(&mut self, input: Input) {
        update_f32s(&mut self.input.stick, input.stick);
        update_f32s(&mut self.input.acceleration, input.acceleration);
        self.input.nunchuk_buttons = input.nunchuk_buttons;
        update_f32s(&mut self.input.left, input.left);
        update_f32s(&mut self.input.right, input.right);
        update_f32s(&mut self.input.triggers, input.triggers);
        self.input.classic_buttons = input.classic_buttons;
        update_f32s(&mut self.input.rates, input.rates);
    }

    pub fn read(
        &mut self,
        block: Block,
        offset: u8,
        out: &mut [u8],
        keys: KeySource<'_>,
    ) -> Result<(), u8> {
        self.check_range(block, offset, out.len())?;
        if out.is_empty() {
            return Ok(());
        }
        if block == Block::Motion {
            for (i, dst) in out.iter_mut().enumerate() {
                *dst = self.mp.read_byte(offset.wrapping_add(i as u8), None);
            }
        } else if let Some(mode) = self.mp_active_mode() {
            let active = Some((mode, &self.input, self.kind != Kind::None));
            for (i, dst) in out.iter_mut().enumerate() {
                *dst = self.mp.read_byte(offset.wrapping_add(i as u8), active);
            }
        } else {
            let tables = self.resolve_tables(keys);
            let (sample, sample_len) = self.ext.sample(self.kind, &self.input);
            for (i, dst) in out.iter_mut().enumerate() {
                let addr = offset.wrapping_add(i as u8);
                let plain = self.ext.read_byte(self.kind, addr, &sample, sample_len);
                *dst = match &tables {
                    Some(t) => encode::transform_byte(plain, usize::from(addr), t),
                    None => plain,
                };
            }
        }
        Ok(())
    }

    pub fn write(&mut self, block: Block, offset: u8, data: &[u8]) -> Result<(), u8> {
        self.check_range(block, offset, data.len())?;
        for (i, &val) in data.iter().enumerate() {
            let addr = offset.wrapping_add(i as u8);
            match block {
                Block::Motion if self.mp.active_mode.is_none() => self.write_motion_byte(addr, val),
                Block::Motion => {}
                Block::Standard => self.write_standard_byte(addr, val),
            }
        }
        Ok(())
    }

    pub fn stream(&mut self, out: &mut [u8], keys: KeySource<'_>) {
        if !self.present() {
            out.fill(0);
            return;
        }
        if out.is_empty() {
            return;
        }
        if let Some(mode) = self.mp_active_mode() {
            let sample = self.next_motion_sample(mode);
            let n = out.len().min(6);
            out[..n].copy_from_slice(&sample[..n]);
            out[n..].fill(0);
            return;
        }
        let tables = self.resolve_tables(keys);
        let (sample, sample_len) = self.ext.sample(self.kind, &self.input);
        for (i, dst) in out.iter_mut().enumerate() {
            let plain = if i < sample_len { sample[i] } else { 0x00 };
            *dst = match &tables {
                Some(t) => encode::transform_byte(plain, 8 + i, t),
                None => plain,
            };
        }
    }

    /// Prepares a sample for a change-driven report. Only an emitted report advances the port.
    pub fn stream_if(
        &mut self,
        out: &mut [u8],
        keys: KeySource<'_>,
        accept: impl FnOnce(&[u8]) -> bool,
    ) -> bool {
        let previous = (self.mp.next_ext, self.mp.last_sample, self.unknown_keys);
        self.stream(out, keys);
        if accept(out) {
            true
        } else {
            (self.mp.next_ext, self.mp.last_sample, self.unknown_keys) = previous;
            false
        }
    }

    pub fn valid_state(&self) -> bool {
        self.events.len <= 8
            && self.ticks_per_second > 0
            && matches!(self.ext.classic_format, 1..=3)
            && matches!(self.mp.inactive_mode, 0 | 4 | 5 | 7)
            && matches!(self.mp.challenge.stage, 0 | 0x02 | 0x0E | 0x14 | 0x1A)
            && (self.mp.challenge.deadline.is_none()
                || matches!(self.mp.challenge.stage, 0x02 | 0x14))
            && (self.mp.challenge.second.is_none() || self.mp.challenge.stage == 0x14)
            && self.mp.pending.as_ref().is_none_or(|pending| {
                self.motion_plus
                    && self.mp.init
                    && self.mp.active_mode.is_none()
                    && matches!(pending.mode, 4 | 5 | 7)
            })
            && self
                .mp
                .active_mode
                .is_none_or(|mode| self.motion_plus && self.mp.init && matches!(mode, 4 | 5 | 7))
    }

    pub fn take_status_event(&mut self) -> Option<bool> {
        self.events.pop()
    }

    pub fn present(&self) -> bool {
        self.mp.pending.is_none() && (self.mp_active_mode().is_some() || self.kind != Kind::None)
    }

    pub fn unknown_keys(&self) -> u64 {
        self.unknown_keys
    }

    pub fn completed_key(&self) -> Option<&[u8; 16]> {
        (self.ext.state == InitState::Keyed && self.ext.key_written == u16::MAX)
            .then_some(&self.ext.active_key)
    }

    /// The MotionPlus mode currently answering on the standard block, if any.
    pub fn mp_active_mode(&self) -> Option<u8> {
        self.motion_plus.then_some(self.mp.active_mode).flatten()
    }

    fn check_range(&self, block: Block, offset: u8, len: usize) -> Result<(), u8> {
        let answers = match block {
            Block::Standard => self.present(),
            Block::Motion => {
                self.motion_plus && self.mp.active_mode.is_none() && self.mp.pending.is_none()
            }
        };
        if !answers {
            return Err(7);
        }
        if len > 256 - usize::from(offset) {
            return Err(8);
        }
        Ok(())
    }

    fn resolve_tables(&mut self, keys: KeySource<'_>) -> Option<Tables> {
        if self.ext.state != InitState::Keyed {
            return None;
        }
        if self.ext.active_key == [0; 16] {
            return Some(encode::ZERO_KEY_TABLES);
        }
        let tables = keys(&self.ext.active_key);
        if tables.is_none() {
            self.unknown_keys = self.unknown_keys.saturating_add(1);
        }
        tables
    }

    fn write_motion_byte(&mut self, addr: u8, val: u8) {
        if addr == 0xFE {
            if self.mp.init
                && matches!(val, 4 | 5 | 7)
                && self.mp.active_mode.is_none()
                && self.mp.pending.is_none()
            {
                let deadline = self.now.saturating_add(self.micros_to_ticks(ACTIVATION_US));
                self.mp.pending = Some(PendingActivation {
                    mode: val,
                    deadline,
                });
                if self.kind != Kind::None {
                    self.events.push(false);
                }
            }
        } else if addr < 0xFA {
            self.mp.regs[usize::from(addr)] = val;
            if addr == 0xF0 && val == 0x55 {
                self.mp.init = true;
            }
        }
    }

    fn write_standard_byte(&mut self, addr: u8, val: u8) {
        if let Some(mode) = self.mp_active_mode() {
            if addr == 0xF0 && val == 0x55 {
                self.mp.active_mode = None;
                self.mp.init = true;
                self.mp.inactive_mode = mode;
                self.mp.next_ext = false;
                self.mp.last_sample = None;
                self.mp.challenge.cancel();
                self.events.push(false);
                self.events.push(self.kind != Kind::None);
                if self.kind != Kind::None {
                    self.ext.state = InitState::Off;
                    self.ext.expecting_key = false;
                    self.ext.write_byte(self.kind, 0xF0, 0x55);
                }
            } else if addr < 0xFA {
                self.mp.regs[usize::from(addr)] = val;
                if addr == 0xF1 && self.mp.challenge.stage == 0x0E {
                    let us = if val == 0 {
                        CHALLENGE_SECOND_ZERO_US
                    } else {
                        CHALLENGE_SECOND_NONZERO_US
                    };
                    let deadline = self.now.saturating_add(self.micros_to_ticks(us));
                    self.mp.challenge.select_second(val, deadline);
                }
            }
        } else if self.kind != Kind::None {
            self.ext.write_byte(self.kind, addr, val);
        }
    }

    fn next_motion_sample(&mut self, mode: u8) -> [u8; 6] {
        let ext_connected = self.kind != Kind::None;
        let matches_mode = match mode {
            5 => self.kind == Kind::Nunchuk,
            7 => self.kind == Kind::Classic && self.ext.classic_format == 1,
            _ => false,
        };
        let sample = if !matches_mode || !self.mp.next_ext {
            self.mp.next_ext = matches_mode;
            encode::motion_plus(&self.input, ext_connected)
        } else {
            self.mp.next_ext = false;
            match mode {
                5 => encode::nunchuk_passthrough(&self.input, ext_connected),
                _ => encode::classic_passthrough(&self.input, ext_connected),
            }
        };
        self.mp.last_sample = Some(sample);
        sample
    }
}

fn data_index(addr: u8, len: usize) -> Option<usize> {
    let a = usize::from(addr);
    (a >= 8 && a < 8 + len)
        .then_some(a.wrapping_sub(8))
        .or_else(|| (a < len).then_some(a))
}

fn update_f32s<const N: usize>(dst: &mut [f32; N], src: [f32; N]) {
    for (d, s) in dst.iter_mut().zip(src) {
        if !s.is_nan() {
            *d = s;
        }
    }
}

mod answer_bytes {
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub fn serialize<S: Serializer>(value: &[u8; 64], serializer: S) -> Result<S::Ok, S::Error> {
        value.as_slice().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 64], D::Error> {
        let bytes = Vec::<u8>::deserialize(deserializer)?;
        bytes
            .try_into()
            .map_err(|bytes: Vec<u8>| D::Error::invalid_length(bytes.len(), &"64 answer bytes"))
    }
}

mod register_bytes {
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub fn serialize<S: Serializer>(value: &[u8; 256], serializer: S) -> Result<S::Ok, S::Error> {
        value.as_slice().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 256], D::Error> {
        let bytes = Vec::<u8>::deserialize(deserializer)?;
        bytes
            .try_into()
            .map_err(|bytes: Vec<u8>| D::Error::invalid_length(bytes.len(), &"256 register bytes"))
    }
}

mod float_bits {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer, const N: usize>(
        value: &[f32; N],
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        [u32; N]: Serialize,
    {
        value.map(f32::to_bits).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>, const N: usize>(
        deserializer: D,
    ) -> Result<[f32; N], D::Error>
    where
        [u32; N]: Deserialize<'de>,
    {
        Ok(<[u32; N]>::deserialize(deserializer)?.map(f32::from_bits))
    }
}
