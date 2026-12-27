use crate::{Machine, Profile, ppc::*};

#[derive(Clone, Copy)]
struct Rule {
    read: bool,
    write: u32,
    user: bool,
    index: u16,
}

fn rule(profile: Profile, spr: u16) -> Option<Rule> {
    let mut rule = Rule {
        read: true,
        write: u32::MAX,
        user: false,
        index: spr,
    };
    rule.write = match spr {
        1 => {
            rule.user = true;
            XER_WRITE_MASK
        }
        8 | 9 => {
            rule.user = true;
            u32::MAX
        }
        18 | 19 | 22 | 26 | 27 | 272..=275 | 953..=955 | 957..=958 => u32::MAX,
        25 => 0xffff_01ff,
        268 | 269 => {
            rule.user = true;
            0
        }
        282 => 0x8000_003f,
        284 | 285 => {
            rule.read = false;
            u32::MAX
        }
        287 => 0,
        528..=543 => {
            if spr & 1 == 0 {
                0xfffe_1fff
            } else {
                0xfffe_007b
            }
        }
        560..=575 if profile == Profile::Wii => {
            if spr & 1 == 0 {
                0xfffe_1fff
            } else {
                0xfffe_007b
            }
        }
        912..=919 => 0x3f07_3f07,
        920 => 0x70ff_0000,
        921 => 0xffff_ffe0,
        922 | 923 => 0xffff_ffff,
        936..=942 => {
            rule.user = true;
            rule.index = spr + 16;
            0
        }
        943 => {
            rule.user = true;
            0
        }
        959 => 0, // SDA and USDA are compatibility slots (750CL §2.1.2.6).
        952 => 0xffff_ffff,
        956 => 0xffc0_0000,
        1008 => 0xcbf1_ffed,
        1009 => 0,
        1010 => 0xffff_ffff,
        1011 if profile == Profile::Wii => 0x7f78_0000,
        1012 | 1018 if profile == Profile::Wii => 0,
        1013 => 0xffff_ffff,
        1017 => 0xc06c_0000,
        1019 => 0x0000_01ff,
        1020 | 1021 => 0x3f80_0007,
        1022 => 0x0000_3fff,
        _ => return None,
    };
    Some(rule)
}

impl Machine {
    /// The write mask of a special-purpose register that only holds its value, so that
    /// reading and writing it have no other effect, when the CPU may access it with MSR
    /// `msr`: XER, LR, CTR, DSISR, DAR, SRR0, SRR1, SPRG0-3 and GQR0-7.
    pub(crate) fn plain_register(&self, spr: u16, msr: u32) -> Option<u32> {
        if !matches!(spr, 1 | 8 | 9 | 18 | 19 | 26 | 27 | 272..=275 | 912..=919) {
            return None;
        }
        let rule = rule(self.config.profile, spr)?;
        (rule.read && rule.index == spr && (rule.user || msr & MSR_PR == 0)).then_some(rule.write)
    }

    /// Time base at the start of a translated instruction (spec 05 section 4).
    /// Include both uncommitted region instructions and previously deferred clock updates.
    #[inline]
    pub fn region_time_base(&self, executed: u32) -> u64 {
        let cycles = self.pending_clock_cycles
            + u64::from(executed) * u64::from(self.config.cycles_per_instruction);
        let bus = u64::from(self.config.bus_hz);
        let divisor = 4 * u64::from(self.config.core_hz);
        let ticks = if cycles <= 0x0fff_ffff && self.fraction < u128::from(divisor) {
            (self.fraction as u64 + cycles * bus) / divisor
        } else {
            ((self.fraction + u128::from(cycles) * u128::from(bus)) / u128::from(divisor)) as u64
        };
        self.tb.wrapping_add(ticks)
    }

    pub(crate) fn read_register(&self, spr: u16) -> Result<u32> {
        match spr {
            268 => return Ok(self.tb as u32),
            269 => return Ok((self.tb >> 32) as u32),
            22 => {
                return if self.cpu.msr & MSR_PR == 0 {
                    Ok(self.cpu.spr[22])
                } else {
                    Err(PRIVILEGED.into())
                };
            }
            _ => {}
        }
        let rule = rule(self.config.profile, spr).ok_or(ILLEGAL)?;
        if !rule.user && self.cpu.msr & MSR_PR != 0 {
            return Err(PRIVILEGED.into());
        }
        if !rule.read {
            return Err(ILLEGAL.into());
        }
        Ok(match spr {
            1 => self.cpu.xer,
            8 => self.cpu.lr,
            9 => self.cpu.ctr,
            287 => self.config.pvr,
            _ => self.cpu.spr[rule.index as usize],
        })
    }

    pub(crate) fn write_register(&mut self, spr: u16, value: u32) -> Result<()> {
        let rule = rule(self.config.profile, spr).ok_or(ILLEGAL)?;
        if self.cpu.msr & MSR_PR != 0 && !(rule.user && rule.write != 0) {
            return Err(PRIVILEGED.into());
        }
        if matches!(spr, 943 | 959 | 1009) {
            return Ok(()); // Compatibility writes or read-only PLL pins.
        }
        if rule.write == 0 {
            return Err(ILLEGAL.into());
        }
        let value = value & rule.write;
        if matches!(spr, 528..=535 | 560..=567 | 1011) {
            // A compiled block was entered under the old instruction mapping.
            self.invalidate_visibility();
            self.ibat_valid = false;
            self.entry_check_needed = true;
        }
        if matches!(spr, 536..=543 | 568..=575 | 920 | 921 | 1011) {
            self.dbat_valid = false;
            self.disarm_inline_gather();
            self.disarm_locked_stores();
            self.set_fast_mem_mask(0);
        }
        match spr {
            1 => self.cpu.xer = value,
            8 => self.cpu.lr = value,
            9 => self.cpu.ctr = value,
            22 => {
                self.decrementer_pending |=
                    (self.cpu.spr[22] & 0x8000_0000 == 0) && (value & 0x8000_0000 != 0);
                self.cpu.spr[22] = value;
                self.decrementer_deadline = 0;
                self.play_forget_mtmsr_due();
                self.reclamp_dsp();
            }
            284 => {
                self.tb = (self.tb & 0xffff_ffff_0000_0000) | u64::from(value);
                self.play_forget_time_base();
            }
            285 => {
                self.tb = (u64::from(value) << 32) | (self.tb & 0xffff_ffff);
                self.play_forget_time_base();
            }
            1008 => {
                if value & 0x800 != 0 {
                    self.invalidate_all();
                }
                self.cpu.spr[1008] = value & !0x0c00;
            }
            1011 => self.cpu.spr[1011] = value | 0x8000_0000,
            25 => {
                let was_active = self.page_table_active();
                self.cpu.spr[25] = value;
                self.flush_page_translations();
                // Blocks compiled without a page table lack the inline page lookup.
                if !was_active && self.page_table_active() {
                    self.jit_invalidate_all();
                }
            }
            921 => {
                self.cpu.spr[921] = value;
                self.disarm_inline_gather();
                if let Some(hw) = &mut self.hardware {
                    hw.fifo_discard();
                }
            }
            923 => {
                self.cpu.spr[923] = value & !3;
                if value & 3 == 2 && self.cpu.spr[920] & crate::ppc::HID2_LCE != 0 {
                    self.locked_dma(self.cpu.spr[922], value);
                }
            }
            _ => self.cpu.spr[rule.index as usize] = value,
        }
        Ok(())
    }

    fn locked_dma(&mut self, upper: u32, lower: u32) {
        let start = upper & !31;
        let locked = lower & !31;
        let load = lower & 16 != 0;
        let count = ((upper & 31) << 2) | ((lower >> 2) & 3);
        let count = if count == 0 { 128 } else { count };
        let to_port = start == crate::hw::FIFO && !load;
        for block in 0..count {
            let offset = block * 32;
            let cache = locked.wrapping_add(offset).wrapping_sub(0xe000_0000) as usize;
            if cache >= self.locked.len() {
                continue;
            }
            let memory = start.wrapping_add(offset);
            if load {
                if let Some(bytes) = self.ram(memory, 32) {
                    let bytes: [u8; 32] = bytes.try_into().expect("fixed-width slice");
                    self.locked[cache..cache + 32].copy_from_slice(&bytes);
                    self.clear_reservation(locked.wrapping_add(offset), 32);
                }
            } else {
                let bytes: [u8; 32] = self.locked[cache..cache + 32]
                    .try_into()
                    .expect("fixed-width slice");
                if to_port {
                    self.with_hardware(|hw, cx| hw.fifo_append_dma(&bytes, cx));
                } else {
                    let _ = self.write_physical(memory, &bytes);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, NullBus};

    #[test]
    fn translated_time_base_matches_clock_at_instruction_start() {
        let mut config = Config::new(Profile::Wii);
        config.core_hz = 113;
        config.bus_hz = 37;
        config.cycles_per_instruction = 3;
        let mut machine = Machine::new(config, NullBus);
        for pending in [0, 11, 1 << 29] {
            for executed in [0, 1, 17] {
                machine.tb = u64::MAX;
                machine.fraction = 435;
                machine.pending_clock_cycles = pending;
                let projected = machine.region_time_base(executed);
                machine.sync_clock();
                machine.advance_clock(u64::from(executed) * 3);
                assert_eq!(projected, machine.tb);
            }
        }
    }
}
