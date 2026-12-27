use crate::Core;

/// What a ROM address does. `None` for every other address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomRoutine {
    Loader,
    SwitchProgram,
    MixOne,
    MixTwo,
    MixOneRamp,
    MixTwoRamp,
}

impl RomRoutine {
    pub fn at(address: u16) -> Option<RomRoutine> {
        match address {
            0x8000 => Some(Self::Loader),
            0x80B5 => Some(Self::SwitchProgram),
            0x81F9 => Some(Self::MixOne),
            0x80E7 => Some(Self::MixTwo),
            0x845D => Some(Self::MixOneRamp),
            0x8282 => Some(Self::MixTwoRamp),
            _ => None,
        }
    }

    /// DSP instructions' worth of time of the mixing routines; 0 for the others.
    pub fn instructions(self) -> u32 {
        match self {
            Self::MixOne => 200,
            Self::MixTwo => 400,
            Self::MixOneRamp => 280,
            Self::MixTwoRamp => 560,
            Self::Loader | Self::SwitchProgram => 0,
        }
    }
}

/// What 0x80B5 asks for, from the registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgramSwitch {
    pub instruction_source: u32,
    pub instruction_destination: u16,
    pub instruction_bytes: u16,
    pub data_source: u32,
    pub data_destination: u16,
    pub data_bytes: u16,
    pub start: u16,
}

impl Core {
    pub fn program_switch(&self) -> ProgramSwitch {
        ProgramSwitch {
            instruction_source: (u32::from(self.regs.ix[0]) << 16) | u32::from(self.regs.ix[1]),
            instruction_destination: self.regs.ix[2],
            instruction_bytes: self.regs.ix[3],
            data_source: (u32::from(self.regs.ax_h[0]) << 16) | u32::from(self.regs.ax_l[0]),
            data_destination: self.regs.ax_h[1],
            data_bytes: self.regs.ax_l[1],
            start: self.regs.ar[0],
        }
    }

    /// Re-enter uploaded code with the program-start stack state.
    pub fn resume_switched_program(&mut self, start: u16) {
        self.regs.stacks = Default::default();
        self.pc = start;
        self.defer_exception = false;
        self.loop_atomic = false;
        self.range_event = None;
    }

    /// Performs a mixing routine on data memory and registers; nothing for the other two.
    /// Does not touch the program counter or the stacks.
    pub fn mix(&mut self, routine: RomRoutine) {
        let (two_channels, ramped) = match routine {
            RomRoutine::MixOne => (false, false),
            RomRoutine::MixTwo => (true, false),
            RomRoutine::MixOneRamp => (false, true),
            RomRoutine::MixTwoRamp => (true, true),
            RomRoutine::Loader | RomRoutine::SwitchProgram => return,
        };

        let params = self.regs.ar[1];
        let vol1 = self.read_rom_data(params);
        let step1 = if ramped {
            self.read_rom_data(params.wrapping_add(1))
        } else {
            0
        };
        let (vol2, step2) = if two_channels {
            let volume = self.read_rom_data(params.wrapping_add(2));
            let step = if ramped {
                self.read_rom_data(params.wrapping_add(3))
            } else {
                0
            };
            (volume, step)
        } else {
            (0, 0)
        };

        let last1 = self.mix_channel(self.regs.ar[0], self.regs.ar[2], vol1, step1);
        if ramped {
            let next_vol1 = vol1.wrapping_add(32_u16.wrapping_mul(step1));
            self.write_rom_data(params, next_vol1);
        }
        self.regs.ax_l[0] = last1;

        if two_channels {
            let last2 = self.mix_channel(self.regs.ix[0], self.regs.ix[1], vol2, step2);
            if ramped {
                let next_vol2 = vol2.wrapping_add(32_u16.wrapping_mul(step2));
                self.write_rom_data(params.wrapping_add(2), next_vol2);
            }
            self.regs.ax_h[1] = last2;
        }
    }

    /// The return the routine ends with: pops the call stack into the program counter, as RET does.
    pub fn rom_return(&mut self) {
        self.pc = self.regs.stacks[0].pop().0;
    }

    fn read_rom_data(&self, address: u16) -> u16 {
        match address {
            0x0000..=0x0FFF => self.dmem.get(usize::from(address)).copied().unwrap_or(0),
            0x1000..=0x17FF => self
                .coef
                .get(usize::from(address - 0x1000))
                .copied()
                .unwrap_or(0),
            _ => 0,
        }
    }

    fn write_rom_data(&mut self, address: u16, value: u16) {
        if address <= 0x0FFF {
            self.write_dmem(address, value);
        }
    }

    fn mix_channel(&mut self, input: u16, destination: u16, volume: u16, step: u16) -> u16 {
        let mut contribution = 0;
        for i in 0..32_u16 {
            let sample = i32::from(self.read_rom_data(input.wrapping_add(i)) as i16);
            let hi_addr = destination.wrapping_add(i * 2);
            let lo_addr = hi_addr.wrapping_add(1);
            let hi = self.read_rom_data(hi_addr);
            let lo = self.read_rom_data(lo_addr);
            let current = (i32::from(hi) << 16) | i32::from(lo);

            // The signed sample times the unsigned Q15 volume fits in i32.
            // Round down before adding each contribution to the integer PCM plane.
            let sample_volume = i32::from(volume.wrapping_add(i.wrapping_mul(step)));
            contribution = (sample * sample_volume) >> 15;
            let sum = current.saturating_add(contribution);

            self.write_rom_data(hi_addr, (sum >> 16) as u16);
            self.write_rom_data(lo_addr, sum as u16);
        }
        contribution.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as u16
    }
}
