use crate::{Bus, Core, Event, Registers, instruction_len};

/// IFX values whose reads have no side effects and remain fixed while the CPU
/// makes no DSP register access.
#[derive(Clone, Copy)]
pub struct PollInputs {
    pub cpu_mail_high: u16,
    pub dsp_mail_high: u16,
    pub dma_control: u16,
    pub aram_dma_mask: u16,
}

impl Bus for PollInputs {
    fn read_register(&mut self, address: u16) -> u16 {
        match address {
            0xffc9 => self.dma_control,
            0xffef => self.aram_dma_mask,
            0xfffc => self.dsp_mail_high,
            0xfffe => self.cpu_mail_high,
            _ => unreachable!("only polled IFX registers may be read"),
        }
    }

    fn write_register(&mut self, _address: u16, _value: u16) {
        unreachable!("polling instructions cannot write IFX");
    }
}

fn input_mask(address: u16) -> Option<u64> {
    let shift = match address {
        0xffc9 => 0,
        0xffef => 16,
        0xfffc => 32,
        0xfffe => 48,
        _ => return None,
    };
    Some(u64::from(u16::MAX) << shift)
}

impl PollInputs {
    fn bits(self) -> u64 {
        u64::from(self.dma_control)
            | u64::from(self.aram_dma_mask) << 16
            | u64::from(self.dsp_mail_high) << 32
            | u64::from(self.cpu_mail_high) << 48
    }
}

/// A proven side-effect-free DSP wait period.
#[derive(Clone, Copy)]
pub struct PollPeriod {
    pub instructions: u8,
    pub includes_clr: bool,
}

const CACHE_SIZE: usize = 64;

/// One direct-mapped IMEM cache entry. The jump target is fixed by its operand.
#[derive(Clone)]
pub(super) struct PollAnalysis {
    branch: u16,
    shape: Option<PollShape>,
    confirmation: Option<Confirmation>,
}

#[derive(Clone, Copy)]
struct PollShape {
    period: PollPeriod,
    input_mask: u64,
    uses_short_load: bool,
}

// Only the masked inputs and this exact register state were simulated.
#[derive(Clone)]
struct Confirmation {
    registers: Registers,
    inputs: u64,
    stable: bool,
}

impl Core {
    /// Proves that a taken backward jump repeats the same register state after
    /// at least eight side-effect-free instructions. Returns the period in instructions.
    #[inline]
    pub fn poll_period(
        &mut self,
        branch: u16,
        inputs: impl FnOnce() -> PollInputs,
    ) -> Option<PollPeriod> {
        let start = self.pc;
        if start > branch
            || branch >= 0x1000
            || !matches!(self.instruction_word(branch)?, 0x0290..=0x029f)
            || self.instruction_word(branch.wrapping_add(1))? != start
            || self.pending != 0
            || self.defer_exception
            || self.regs.stacks[2].len != 0
        {
            return None;
        }

        self.cached_poll_period(start, branch, inputs)
    }

    fn cached_poll_period(
        &mut self,
        start: u16,
        branch: u16,
        inputs: impl FnOnce() -> PollInputs,
    ) -> Option<PollPeriod> {
        let index = usize::from(branch) % CACHE_SIZE;
        if self.imem.polling.is_empty() {
            self.imem.polling.resize_with(CACHE_SIZE, || None);
        }
        if self.imem.polling[index]
            .as_ref()
            .is_none_or(|analysis| analysis.branch != branch)
        {
            self.imem.polling[index] = Some(PollAnalysis {
                branch,
                shape: poll_shape(start, branch, |pc| self.instruction_word(pc)),
                confirmation: None,
            });
        }
        let analysis = self.imem.polling[index].as_ref()?;
        let shape = analysis.shape?;
        if shape.uses_short_load && self.regs.config != 0xff {
            return None;
        }

        let inputs = inputs();
        let used_inputs = inputs.bits() & shape.input_mask;
        if let Some(confirmation) = &analysis.confirmation
            && confirmation.inputs == used_inputs
            && confirmation.registers == self.regs
        {
            // Each instruction in the shape clears this transient event.
            self.range_event = None;
            return confirmation.stable.then_some(shape.period);
        }

        let registers = self.regs;
        let stable = self.confirm_poll_period(start, shape.period.instructions, inputs);
        if let Some(analysis) = &mut self.imem.polling[index] {
            analysis.confirmation = Some(Confirmation {
                registers,
                inputs: used_inputs,
                stable,
            });
        }
        stable.then_some(shape.period)
    }

    #[cold]
    fn confirm_poll_period(&mut self, start: u16, length: u8, mut inputs: PollInputs) -> bool {
        let registers = self.regs;
        let repeated = (0..u8::div_ceil(8, length)).all(|_| {
            (0..length).all(|_| self.step(&mut inputs) == Event::None) && self.pc == start
        });
        let stable = repeated && self.regs == registers;
        self.pc = start;
        self.regs = registers;
        stable
    }
}

// Decoding can rule out non-poll loops before asking for a pre-step mark.
pub(super) fn has_poll_shape(
    start: u16,
    branch: u16,
    word_at: impl Fn(u16) -> Option<u16>,
) -> bool {
    poll_shape(start, branch, word_at).is_some()
}

#[cold]
fn poll_shape(start: u16, branch: u16, word_at: impl Fn(u16) -> Option<u16>) -> Option<PollShape> {
    let mut pc = start;
    let mut length = 1_u8; // Include the backward jump.
    let mut includes_clr = false;
    let mut inputs = 0;
    let mut uses_short_load = false;
    while pc != branch {
        let word = word_at(pc)?;
        match word {
            0x00c0..=0x00c7 | 0x00d8..=0x00df => {
                inputs |= input_mask(word_at(pc.checked_add(1)?)?)?;
            }
            0x2000..=0x27ff => {
                inputs |= input_mask(0xff00 | word & 0xff)?;
                uses_short_load = true;
            }
            // NOP and tests of registers read by this loop.
            0x0000 | 0x8600 | 0x8700 | 0xb100 | 0xb900 => {}
            0x02a0 | 0x03a0 | 0x02c0 | 0x03c0 | 0x0240 | 0x0340 => {}
            // CLR without a parallel operation touches only registers and flags.
            0x8100 | 0x8900 => includes_clr = true,
            _ => return None,
        }
        if length == 32 {
            return None;
        }
        pc = pc.checked_add(instruction_len(word))?;
        if pc > branch {
            return None;
        }
        length += 1;
    }
    Some(PollShape {
        period: PollPeriod {
            instructions: length,
            includes_clr,
        },
        input_mask: inputs,
        uses_short_load,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_poll_analysis_tracks_the_mailbox_and_instruction_words() {
        let mut core = Core::new();
        let program = [0x00de, 0xfffe, 0x02c0, 0x8000, 0x029c, 0];
        core.instruction_memory_mut()[..program.len()].copy_from_slice(&program);
        let empty = PollInputs {
            cpu_mail_high: 0,
            dsp_mail_high: 0,
            dma_control: 0,
            aram_dma_mask: 0,
        };
        let full = PollInputs {
            cpu_mail_high: 0x8000,
            ..empty
        };
        assert!(core.poll_period(4, || empty).is_some());
        assert!(core.poll_period(4, || full).is_none());
        assert!(core.poll_period(4, || full).is_none());
        assert!(core.poll_period(4, || empty).is_some());

        // An ineligible read operand gives a structural rejection even after a hit.
        core.instruction_memory_mut()[1] = 0xffff;
        assert!(core.poll_period(4, || panic!("ineligible read")).is_none());
        assert!(core.poll_period(4, || panic!("cached rejection")).is_none());
        core.instruction_memory_mut()[1] = 0xfffe;
        assert!(core.poll_period(4, || empty).is_some());
    }

    #[test]
    fn short_poll_load_uses_the_current_address_page() {
        let mut core = Core::new();
        core.instruction_memory_mut()[..3].copy_from_slice(&[0x20fe, 0x029f, 0]);
        let inputs = PollInputs {
            cpu_mail_high: 0,
            dsp_mail_high: 0,
            dma_control: 0,
            aram_dma_mask: 0,
        };
        core.set_register(18, 0);
        assert!(core.poll_period(1, || panic!("DMEM read")).is_none());
        core.set_register(18, 0xff);
        assert!(core.poll_period(1, || inputs).is_some());
        core.set_register(18, 0);
        assert!(core.poll_period(1, || panic!("DMEM read")).is_none());
    }
}
