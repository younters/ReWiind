use super::{Context, Frame, ipc::Transport, merge, read_word, serial::Serial, write_word};
use alchemii_render::{Command, Present, decode_yuyv};
use serde::{Deserialize, Serialize};

const IRQ_STATUS: u32 = 1 << 31;
const IRQ_ENABLE: u32 = 1 << 28;
const NON_INTERLACED: u32 = 1 << 2;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Video {
    regs: [u32; 32],
    anchor: u64,
    // Phase in guest cycles multiplied by the sample clock. Keeping the numerator avoids
    // accumulating rounding error when a half-line is not an integer number of guest cycles.
    phase: u64,
    at_start: bool,
    presented: bool,
    compares: u8,
    fired: u8,
    field: u64,
    even: bool,
    frozen: Option<FrozenBeam>,
    #[serde(skip)]
    pub(super) non_interlaced_written: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct FrozenBeam {
    phase: u64,
    even: bool,
    at_start: bool,
    presented: bool,
    compares: u8,
    fired: u8,
}

#[derive(Clone, Copy)]
struct Timing {
    sync: u64,
    active: u64,
    blank: [(u64, u64); 2],
    half: u64,
    rate: u32,
}

impl Timing {
    fn active_end(self, even: bool) -> u64 {
        (self.sync + self.blank[usize::from(even)].0 + self.active) * self.half
    }

    fn field_samples(self, even: bool) -> u64 {
        self.active_end(even) + self.blank[usize::from(even)].1 * self.half
    }

    fn compare(self, even: bool, register: u32) -> Option<u64> {
        let h = u64::from(register & 0x7ff);
        let v = u64::from((register >> 16) & 0x7ff);
        if h == 0 || h > self.half * 2 || v == 0 {
            return None;
        }
        let sample = (v - 1) * self.half * 2 + h - 1;
        let base = if even { self.field_samples(false) } else { 0 };
        let within = sample.checked_sub(base)?;
        (within < self.field_samples(even)).then_some(within)
    }

    fn position(self, phase: u64, even: bool, hz: u32) -> (u32, u32) {
        if self.half == 0 {
            return (1, 1);
        }
        let base = if even { self.field_samples(false) } else { 0 };
        let line = self.half * 2;
        let sample = base + phase / u64::from(hz);
        ((sample / line + 1) as u32, (sample % line + 1) as u32)
    }
}

impl Video {
    pub fn valid_state(&self, time: u64) -> bool {
        self.anchor <= time
    }
    pub fn polling(&self) -> bool {
        self.enabled() && self.usable(self.timing())
    }

    pub fn field(&self) -> u64 {
        self.field
    }

    fn enabled(&self) -> bool {
        self.regs[0] & 1 != 0
    }

    fn timing(&self) -> Timing {
        let blank = |word: u32| (u64::from(word & 1023), u64::from((word >> 16) & 1023));
        Timing {
            sync: u64::from((self.regs[0] >> 16) & 15) * 3,
            active: u64::from((self.regs[0] >> 20) & 1023) * 2,
            blank: [blank(self.regs[3]), blank(self.regs[4])],
            half: (self.regs[1] & 511).into(),
            rate: if self.regs[27] & 0x0001_0000 != 0 {
                27_000_000
            } else {
                13_500_000
            },
        }
    }

    fn usable(&self, timing: Timing) -> bool {
        timing.field_samples(false) != 0 && timing.field_samples(true) != 0
    }

    fn phase_at(&self, time: u64, timing: Timing) -> u64 {
        self.phase
            .saturating_add((time - self.anchor).saturating_mul(u64::from(timing.rate)))
    }

    pub fn interrupt(&self) -> bool {
        self.regs[12..16]
            .iter()
            .any(|reg| reg & (IRQ_STATUS | IRQ_ENABLE) == IRQ_STATUS | IRQ_ENABLE)
    }

    pub fn deadline(&self, hz: u32) -> u64 {
        let timing = self.timing();
        if !self.usable(timing) {
            return u64::MAX;
        }
        if self.at_start {
            return self.anchor;
        }
        let mut sample = timing.field_samples(self.even);
        if !self.presented {
            sample = sample.min(timing.active_end(self.even));
        }
        if self.enabled() {
            for (i, &register) in self.regs[12..16].iter().enumerate() {
                if (self.compares | self.fired) & (1 << i) == 0
                    && let Some(compare) = timing.compare(self.even, register)
                {
                    sample = sample.min(compare);
                }
            }
        }
        let phase = sample * u64::from(hz);
        self.anchor.saturating_add(
            phase
                .saturating_sub(self.phase)
                .div_ceil(u64::from(timing.rate)),
        )
    }

    pub fn service(&mut self, cx: &mut Context<'_>, serial: &mut Serial, ipc: Option<&Transport>) {
        let timing = self.timing();
        if self.deadline(cx.hz) != cx.time || !self.usable(timing) {
            return;
        }
        let hz = u64::from(cx.hz);
        let rate = u64::from(timing.rate);
        let samples = timing.field_samples(self.even);
        let cycles = (samples * hz).div_ceil(rate);
        self.phase = self.phase_at(cx.time, timing);
        self.anchor = cx.time;

        if std::mem::take(&mut self.at_start) && self.enabled() {
            serial.field_start(cx.time, cycles, timing.half * 2, timing.rate, self.phase);
        }
        if !self.enabled() {
            serial.cancel_polls();
        }
        if self.enabled() {
            for (i, register) in self.regs[12..16].iter_mut().enumerate() {
                let bit = 1 << i;
                if (self.compares | self.fired) & bit == 0
                    && timing
                        .compare(self.even, *register)
                        .is_some_and(|compare| compare * hz <= self.phase)
                {
                    *register |= IRQ_STATUS;
                    self.fired |= bit;
                }
            }
        }
        if !self.presented && timing.active_end(self.even) * hz <= self.phase {
            self.presented = true;
            let present = self.frame(cx, cycles, ipc);
            if let Some(output) = cx.render_output {
                if output.mode == crate::RenderMode::Mirror {
                    cx.host.present(present.frame.clone());
                } else {
                    cx.yield_requested = true;
                }
                if output.capture_commands {
                    output.publish_copy_provenance();
                    output.sink.submit(Command::Present(present));
                }
            } else {
                cx.host.present(present.frame);
            }
        }
        if samples * hz <= self.phase {
            self.phase -= samples * hz;
            self.field += 1;
            self.even = !self.even;
            if !self.even {
                self.fired = 0;
            }
            self.presented = false;
            self.compares = 0;
            self.at_start = true;
        }
    }

    fn frame(&self, cx: &mut Context<'_>, field_cycles: u64, ipc: Option<&Transport>) -> Present {
        if let Some(output) = cx.render_output.as_mut() {
            output.end_field();
        }
        let picture = self.regs[18] >> 16;
        let width = (picture as usize >> 8 & 127) * 16;
        let height = (self.regs[0] as usize >> 20) & 1023;
        let stride = (picture as usize & 255) * 32;
        let interlaced = self.regs[0] & NON_INTERLACED == 0;
        let buffer = self.regs[if self.even && interlaced { 9 } else { 7 }];
        let address = ((buffer & 0x00ff_ffff)
            << if self.regs[7] & 0x1000_0000 != 0 {
                5
            } else {
                0
            })
            & cx.main_address_mask();
        let defer = cx
            .render_output
            .as_ref()
            .is_some_and(|output| output.mode == crate::RenderMode::External);
        // The sink shows its own copy of such a field, and RAM does not have the pixels.
        let mut retained = false;
        let mut bands = Vec::new();
        let pixels = (self.enabled() && width != 0 && height != 0 && address != 0)
            .then(|| {
                let bytes = (height - 1) * stride + width * 2;
                let copied = cx.read_ram(address, bytes).is_some()
                    && cx
                        .render_output
                        .as_ref()
                        .is_some_and(|out| out.copy_span_may_overlap(address, bytes));
                retained = copied
                    && cx.render_output.as_ref().is_some_and(|out| {
                        out.presents_retained_field(address, width, height, stride)
                    });
                if !retained && let Some(out) = cx.render_output.as_ref().filter(|_| defer) {
                    bands = out.field_bands(address, width, height, stride);
                    retained = copied && out.holds_bands(&bands);
                }
                if copied && !retained {
                    if stride <= width * 2 {
                        cx.resolve_copies(address, bytes);
                    } else {
                        for row in 0..height {
                            cx.resolve_copies(address + (row * stride) as u32, width * 2);
                        }
                    }
                }
                cx.read_ram(address, bytes)
            })
            .flatten();
        let (width, height, rgb, yuyv, source_bytes) = if let Some(pixels) = pixels {
            let (rgb, yuyv) = if defer {
                (Vec::new(), (!retained).then(|| pixels.to_vec()))
            } else {
                (
                    decode_yuyv(pixels, width, height, stride)
                        .expect("VI reads the full span of a field with an even width"),
                    None,
                )
            };
            (width, height, rgb, yuyv, Some(pixels.len()))
        } else {
            (640, 480, vec![0; 640 * 480 * 3], None, None)
        };
        let range = source_bytes.and_then(|bytes| {
            cx.render_output
                .as_mut()
                .map(|output| output.ram.range(address, bytes))
        });
        if let Some(output) = cx.render_output
            && let Some(aspect) = &mut output.aspect
        {
            let field = source_bytes.map(|_| (address, width, height, stride as u32));
            let evidence = aspect.present(&output.ram, field, || {
                ipc.and_then(Transport::widescreen_preference)
            });
            cx.host
                .window_aspect(evidence.aspect == alchemii_render::WindowAspect::Anamorphic);
            output.sink.window_field(evidence);
        }
        Present {
            frame: Frame {
                number: self.field,
                time: cx.time,
                field_cycles,
                width,
                height,
                even: self.even,
                interlaced,
                rgb,
            },
            range,
            stride: stride as u32,
            yuyv,
            bands,
        }
    }

    /// First cycle a byte of the selected VI registers can change without a device event.
    pub fn poll_deadline(&self, offset: u32, width: u8, time: u64, hz: u32) -> Option<u64> {
        let timing = self.timing();
        let mut deadline = u64::MAX;
        for byte in offset..offset + u32::from(width) {
            match byte {
                0..=0x2b | 0x30..=0x67 | 0x6c..=0x6f | 0x72..=0x75 => continue,
                0x2c..=0x2f => {}
                _ => return None,
            }
            if self.frozen.is_some() || !self.usable(timing) {
                continue;
            }
            if hz == 0 || time < self.anchor {
                return None;
            }
            let phase = self.phase_at(time, timing);
            let base = if self.even {
                timing.field_samples(false)
            } else {
                0
            };
            let line = timing.half * 2;
            let sample = base.checked_add(phase / u64::from(hz))?;
            let v = sample / line + 1;
            let h = sample % line + 1;
            let samples = match byte {
                // Upper byte of VCT changes when the line count reaches a multiple of 256.
                0x2c => (v | 255).checked_mul(line)?,
                0x2d => v.checked_mul(line)?,
                0x2e if line < 256 => continue,
                // Upper byte of HCT changes at the next multiple of 256 or line wrap.
                0x2e => ((v - 1) * line).checked_add((h | 255).min(line))?,
                _ => sample.checked_add(1)?,
            };
            let target_phase = samples.checked_sub(base)?.checked_mul(u64::from(hz))?;
            let cycles = target_phase
                .checked_sub(phase)?
                .div_ceil(u64::from(timing.rate));
            deadline = deadline.min(time.saturating_add(cycles));
        }
        Some(deadline)
    }

    pub fn read(&self, offset: u32, width: u8, time: u64, hz: u32, cable: u16) -> Option<u32> {
        read_word(offset, width, |reg| match reg {
            11 => {
                let timing = self.timing();
                let phase = if self.usable(timing) {
                    self.phase_at(time, timing)
                } else {
                    0
                };
                let (phase, even) = self
                    .frozen
                    .as_ref()
                    .map_or((phase, self.even), |frozen| (frozen.phase, frozen.even));
                let (v, h) = timing.position(phase, even, hz);
                Some(v << 16 | h)
            }
            27 => Some(self.regs[27] & 0xffff_0000 | u32::from(cable)),
            _ => self.regs.get(reg).copied(),
        })
    }

    pub fn write(&mut self, offset: usize, width: u8, value: u32, cx: &Context<'_>) -> bool {
        let old = self.timing();
        let enabled = self.enabled();
        let usable = self.usable(old);
        let mut reset = false;
        let handled = write_word(offset as u32, width, value, |reg, mask, bits| {
            let Some(target) = self.regs.get_mut(reg) else {
                return false;
            };
            let writable = match reg {
                0 => {
                    reset = bits & 2 != 0;
                    self.non_interlaced_written |= bits & NON_INTERLACED != 0;
                    0x3fff_03fd
                }
                1 => 0x7f7f_01ff,
                2 => 0x07ff_ffff,
                3 | 4 => 0x03ff_03ff,
                7 => 0x1fff_ffff,
                9 => 0x10ff_ffff,
                11 => 0,
                12..=15 => {
                    *target &= (bits | !mask) | !IRQ_STATUS;
                    0x17ff_07ff
                }
                18 => 0x7fff_ffff,
                27 => 0x0001_ffff,
                _ => u32::MAX,
            };
            merge(target, mask & writable, bits);
            true
        });
        let timing = self.timing();
        if matches!(offset, 0..=0x13 | 0x6c..=0x6d) {
            if usable {
                self.phase = self.phase_at(cx.time, old);
            }
            self.anchor = cx.time;
            if enabled && !self.enabled() {
                self.frozen = Some(FrozenBeam {
                    phase: self.phase,
                    even: self.even,
                    at_start: self.at_start,
                    presented: self.presented,
                    compares: self.compares,
                    fired: self.fired,
                });
            } else if !enabled
                && self.enabled()
                && let Some(frozen) = self.frozen.take()
            {
                self.phase = frozen.phase;
                self.even = frozen.even;
                self.at_start = frozen.at_start;
                self.presented = frozen.presented;
                self.compares = frozen.compares;
                self.fired = frozen.fired;
            }
            if reset || !usable || self.phase >= timing.field_samples(self.even) * u64::from(cx.hz)
            {
                self.phase = 0;
                self.even = false;
                self.presented = false;
                self.compares = 0;
                self.fired = 0;
                self.at_start = true;
                self.frozen = (!self.enabled()).then(|| FrozenBeam {
                    at_start: true,
                    ..FrozenBeam::default()
                });
            }
        }
        // A comparator programmed after its position has passed waits for the next frame.
        if (0x30..0x40).contains(&offset) {
            let i = (offset - 0x30) / 4;
            let phase = self.phase_at(cx.time, timing);
            if timing
                .compare(self.even, self.regs[12 + i])
                .is_some_and(|sample| sample * u64::from(cx.hz) < phase)
            {
                self.compares |= 1 << i;
            } else {
                self.compares &= !(1 << i);
            }
        }
        handled
    }
}
