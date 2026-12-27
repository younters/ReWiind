//! Phase of the ordinary early AX task-reply and list mail polls.
#[derive(Clone, Copy, Debug)]
pub(in crate::hw::dsp) enum Inbox {
    Task,
    Size,
    Address(u16),
    Dma(u32, u16),
}

impl Inbox {
    /// The relevant high-half reads repeat every three DSP clocks. A CPU
    /// store on a read's cycle follows that read. The low-half take is later.
    pub(in crate::hw::dsp) fn take_at(self, anchor: u64, store: u64) -> u64 {
        let (minimum, read_to_take) = match self {
            Self::Task => (60, 24),
            Self::Size => (102, 30),
            Self::Address(_) => (30, 18),
            Self::Dma(..) => unreachable!(),
        };
        let grid = anchor + minimum;
        let earliest = store + read_to_take + 1;
        grid + earliest.saturating_sub(grid).div_ceil(18) * 18
    }
}
