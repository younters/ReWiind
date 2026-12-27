use super::{Context, merge, micros, read_word, write_word};
use serde::{Deserialize, Serialize};

const READ_STATUS: u32 = 0x2020_2020;
const ERRORS: u32 = 0x0f0f_0f0f;
const COMPLETE: u32 = 0x8000_0000;
const COM_ERROR: u32 = 0x2000_0000;

#[derive(Default, Serialize, Deserialize)]
struct Channel {
    output: u32,
    latched_output: u32,
    next_input: Option<[u32; 2]>,
    input: [u32; 2],
    read: u8,
    origin: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Serial {
    channels: [Channel; 4],
    poll: u32,
    control: u32,
    status: u32,
    lock: u32,
    buffer: Vec<u8>,
    transfer: Option<(u64, u32, Vec<u8>)>,
    polls: Option<Polls>,
}

#[derive(Serialize, Deserialize)]
struct Polls {
    next: u64,
    remaining: u32,
    index: u32,
    start: u64,
    line_samples: u64,
    sample_hz: u32,
    spacing: u32,
    phase: u64,
    enables: u32,
    end: u64,
}

impl Default for Serial {
    fn default() -> Self {
        Self {
            channels: Default::default(),
            poll: 0,
            control: 0,
            status: 0,
            lock: 0,
            buffer: vec![0; 128],
            transfer: None,
            polls: None,
        }
    }
}

impl Serial {
    pub fn valid_state(&self) -> bool {
        self.buffer.len() == 128
            && self
                .polls
                .as_ref()
                .is_none_or(|p| p.remaining > 0 && p.sample_hz > 0)
    }
    fn control(&self) -> u32 {
        self.control
            | if self.status & READ_STATUS != 0 {
                1 << 28
            } else {
                0
            }
    }

    pub fn interrupt(&self) -> bool {
        let control = self.control();
        control & 0xc000_0000 == 0xc000_0000 || control & 0x1800_0000 == 0x1800_0000
    }

    pub fn transfer_deadline(&self) -> u64 {
        self.transfer.as_ref().map_or(u64::MAX, |(t, _, _)| *t)
    }

    pub fn poll_deadline(&self) -> u64 {
        self.polls.as_ref().map_or(u64::MAX, |polls| polls.next)
    }

    pub fn field_start(
        &mut self,
        start: u64,
        duration: u64,
        line_samples: u64,
        sample_hz: u32,
        phase: u64,
    ) {
        let remaining = (self.poll >> 8) & 255;
        let enables = self.poll & 0xf0;
        self.polls = (remaining != 0 && enables != 0).then_some(Polls {
            next: start,
            remaining,
            index: 0,
            start,
            line_samples,
            sample_hz,
            spacing: (self.poll >> 16) & 1023,
            phase,
            enables,
            end: start.saturating_add(duration),
        });
    }

    pub fn cancel_polls(&mut self) {
        self.polls = None;
    }

    pub fn read(&mut self, offset: u32, width: u8) -> Option<u32> {
        read_word(offset, width, |reg| {
            let value = match reg {
                0..=11 => {
                    let port = reg / 3;
                    let channel = &mut self.channels[port];
                    let shift = (3 - port) * 8;
                    match reg % 3 {
                        0 => channel.output,
                        input => {
                            channel.read |= 1 << (input - 1);
                            if channel.read == 3 {
                                self.status &= !(0x20 << shift);
                            }
                            let latch = u32::from(self.status & (15 << shift) != 0) << 30;
                            let value =
                                channel.input[input - 1] | if input == 1 { latch } else { 0 };
                            if channel.read == 3
                                && let Some(next) = channel.next_input.take()
                            {
                                channel.input = next;
                                channel.read = 0;
                                self.status |= 0x20 << shift;
                            }
                            value
                        }
                    }
                }
                12 => self.poll,
                13 => self.control(),
                14 => self.status,
                15 => self.lock,
                32..=63 => u32::from_be_bytes(
                    self.buffer[(reg - 32) * 4..(reg - 31) * 4]
                        .try_into()
                        .expect("four-byte serial register"),
                ),
                _ => return None,
            };
            Some(value)
        })
    }

    pub fn write(
        &mut self,
        offset: u32,
        width: u8,
        value: u32,
        cx: &Context<'_>,
        delay: u32,
    ) -> bool {
        write_word(offset, width, value, |reg, mask, bits| {
            match reg {
                0..=11 if reg % 3 == 0 => {
                    let port = reg / 3;
                    merge(&mut self.channels[port].output, mask & 0x00ff_ffff, bits);
                    if self
                        .transfer
                        .as_ref()
                        .is_some_and(|(_, control, _)| (control >> 1 & 3) as usize == port)
                    {
                        self.status |= 0x10 << ((3 - port) * 8);
                    } else {
                        self.copy_output(port);
                    }
                }
                0..=11 => {}
                12 => {
                    merge(&mut self.poll, mask & 0x03ff_ffff, bits);
                    if let Some(polls) = &mut self.polls {
                        polls.enables &= self.poll & 0xf0;
                    }
                }
                13 => {
                    self.control &= !(bits & COMPLETE);
                    let writable = if self.transfer.is_some() {
                        0x4800_0000
                    } else {
                        0x487f_7f06
                    };
                    merge(&mut self.control, mask & writable, bits);
                    if self.transfer.is_none() && bits & 1 != 0 {
                        self.control = self.control & !COM_ERROR | 1;
                        let outgoing = packet_len(self.control >> 16);
                        self.transfer = Some((
                            cx.time.saturating_add(micros(cx.hz, delay)),
                            self.control,
                            self.buffer[..outgoing].to_vec(),
                        ));
                    }
                }
                14 => {
                    self.status &= !(bits & ERRORS);
                    if bits & COMPLETE != 0 {
                        for port in 0..4 {
                            self.copy_output(port);
                        }
                    }
                }
                15 => merge(&mut self.lock, mask, bits),
                32..=63 => {
                    let bytes = self.buffer[(reg - 32) * 4..(reg - 31) * 4]
                        .try_into()
                        .expect("four-byte serial register");
                    let mut word = u32::from_be_bytes(bytes);
                    merge(&mut word, mask, bits);
                    self.buffer[(reg - 32) * 4..(reg - 31) * 4]
                        .copy_from_slice(&word.to_be_bytes());
                }
                _ => return false,
            }
            true
        })
    }

    pub fn finish_transfer(&mut self, cx: &mut Context<'_>, field: u64) {
        if self
            .transfer
            .as_ref()
            .is_some_and(|(t, _, _)| *t == cx.time)
        {
            let (_, control, packet) = self.transfer.take().expect("transfer deadline matched");
            let port = ((control >> 1) & 3) as usize;
            let count = packet_len(control >> 8);
            let response = self.response(port, &packet, field, cx);
            if response.is_none() {
                self.control |= COM_ERROR;
            }
            let data = response.unwrap_or([0; 10]);
            self.buffer[..count].fill(0);
            let valid = count.min(data.len());
            self.buffer[..valid].copy_from_slice(&data[..valid]);
            self.control = self.control & !1 | COMPLETE;
            self.copy_output(port);
        }
    }

    pub fn poll(&mut self, cx: &mut Context<'_>, field: u64) {
        if self.poll_deadline() == cx.time {
            let mut polls = self.polls.take().expect("poll deadline matched");
            for port in 0..4 {
                if polls.enables & (0x80 >> port) == 0 {
                    continue;
                }
                let packet = self.channels[port].latched_output.to_be_bytes();
                let response = self.response(port, &packet[1..], field, cx);
                let input = response.unwrap_or([0; 10]);
                let channel = &mut self.channels[port];
                let next = [
                    u32::from_be_bytes(input[..4].try_into().expect("fixed-width slice"))
                        & 0x3fff_ffff
                        | (u32::from(response.is_none()) << 31),
                    u32::from_be_bytes(input[4..8].try_into().expect("fixed-width slice")),
                ];
                if channel.read == 1 {
                    channel.next_input = Some(next);
                } else {
                    channel.input = next;
                    channel.read = 0;
                    self.status |= 0x20 << ((3 - port) * 8);
                }
            }
            polls.index += 1;
            polls.remaining -= 1;
            let samples = u64::from(polls.index * polls.spacing) * polls.line_samples;
            polls.next = polls.start.saturating_add(
                (samples * u64::from(cx.hz))
                    .saturating_sub(polls.phase)
                    .div_ceil(u64::from(polls.sample_hz)),
            );
            if polls.remaining != 0 && polls.next < polls.end {
                self.polls = Some(polls);
            }
        }
    }

    fn copy_output(&mut self, port: usize) {
        let channel = &mut self.channels[port];
        channel.latched_output = channel.output;
        self.status &= !(0x10 << ((3 - port) * 8));
    }

    fn response(
        &mut self,
        port: usize,
        packet: &[u8],
        frame: u64,
        cx: &mut Context<'_>,
    ) -> Option<[u8; 10]> {
        let response = cx.host.controller(port, frame, cx.time).and_then(|state| {
            let channel = &mut self.channels[port];
            let mut data = [0; 10];
            match packet {
                [0x00 | 0xff, ..] => {
                    if packet[0] == 0xff {
                        channel.origin = false;
                    }
                    data[0] = 9;
                }
                [0x40, mode, motor, ..] => {
                    let mode = *mode & 7;
                    if motor & 3 <= 2 {
                        cx.host.rumble(port, motor & 3);
                    }
                    let [cx, cy] = state.c_stick;
                    let [l, r] = state.triggers;
                    let [a, b] = state.analog_buttons;
                    let pair = |first: u8, second: u8| (first & 0xf0) | (second >> 4);
                    data[0] = (state.buttons as u8 & 31) | (u8::from(!channel.origin) << 5);
                    data[1] = (state.buttons >> 5) as u8 & 127 | 128;
                    data[2..4].copy_from_slice(&state.stick);
                    data[4..8].copy_from_slice(&match mode {
                        1 => [pair(cx, cy), l, r, pair(a, b)],
                        2 => [pair(cx, cy), pair(l, r), a, b],
                        3 => [cx, cy, l, r],
                        4 => [cx, cy, a, b],
                        _ => [cx, cy, pair(l, r), pair(a, b)],
                    });
                }
                [0x41, ..] | [0x42, 0, 0, ..] => {
                    channel.origin = true;
                    data[1] = 128;
                    data[2..6].fill(128);
                }
                _ => return None,
            }
            Some(data)
        });
        if response.is_none() {
            self.status |= 8 << ((3 - port) * 8);
        }
        response
    }
}

fn packet_len(encoded: u32) -> usize {
    ((encoded as usize & 127).wrapping_sub(1) & 127) + 1
}
