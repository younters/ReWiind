//! Spec 05 section 9. Exchange DSP state and RAM changes at guest-time boundaries.

use super::{
    Context, Dsp, HALT, INTERRUPT_DSP, MASKS, Program, RESET, SELECT, STATUSES, processor,
};
use crate::hw::Host;
#[cfg(all(feature = "desktop", not(target_arch = "wasm32")))]
use crate::hw::Services;

const PAGE: usize = 4096;
// Active audio programs can pause for several milliseconds between groups of
// serialized commands. Keep the short cadence across those pauses.
const MAIL_BURST_GAP_QUANTA: u64 = 16;
const MAIL_BURST_REQUESTS: u8 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bank {
    Mem1,
    Mem2,
    Aux,
}

impl Bank {
    const ALL: [Self; 3] = [Self::Mem1, Self::Mem2, Self::Aux];

    pub(crate) fn main(address: u32) -> (Self, usize) {
        let bank = if address < 0x1000_0000 {
            Self::Mem1
        } else {
            Self::Mem2
        };
        (bank, (address - bank.base()) as usize)
    }

    fn base(self) -> u32 {
        match self {
            Self::Mem2 => 0x1000_0000,
            _ => 0,
        }
    }
}

pub(crate) struct Dirty([Vec<u64>; 3]);

impl Dirty {
    #[cfg(any(
        all(
            test,
            target_arch = "aarch64",
            any(target_os = "linux", target_os = "macos")
        ),
        all(feature = "desktop", not(target_arch = "wasm32")),
    ))]
    pub(crate) fn new(sizes: [usize; 3]) -> Self {
        Self(sizes.map(|size| vec![0; size.div_ceil(PAGE * 64)]))
    }

    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")))]
    #[inline]
    pub(crate) fn mem1_words_mut_ptr(&mut self) -> *mut u64 {
        self.0[Bank::Mem1 as usize].as_mut_ptr()
    }

    #[cfg(all(
        test,
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos")
    ))]
    pub(crate) fn mem1_words(&self) -> &[u64] {
        &self.0[Bank::Mem1 as usize]
    }

    #[inline]
    pub(crate) fn mark(&mut self, bank: Bank, start: usize, len: usize) {
        if len == 0 {
            return;
        }
        let first = start / PAGE;
        let last = (start + len - 1) / PAGE;
        let words = &mut self.0[bank as usize];
        words[first / 64] |= 1 << (first % 64);
        if first != last {
            Self::mark_following(words, first + 1, last);
        }
    }

    #[cold]
    fn mark_following(words: &mut [u64], first: usize, last: usize) {
        for page in first..=last {
            words[page / 64] |= 1 << (page % 64);
        }
    }

    fn clear(&mut self) {
        self.0.iter_mut().for_each(|bank| bank.fill(0));
    }

    fn copy_to_worker(&mut self, ram: [&[u8]; 3], shadow: &mut [Vec<u8>; 3]) {
        for ((bank, bytes), copy) in Bank::ALL.into_iter().zip(ram).zip(shadow) {
            for (index, word) in self.0[bank as usize].iter_mut().enumerate() {
                let mut dirty = std::mem::take(word);
                while dirty != 0 {
                    let page = index * 64 + dirty.trailing_zeros() as usize;
                    let start = page * PAGE;
                    let range = start..(start + PAGE).min(bytes.len());
                    copy[range.clone()].copy_from_slice(&bytes[range]);
                    dirty &= dirty - 1;
                }
            }
        }
    }
}

pub(crate) enum MemoryChanges<'a> {
    None,
    Dirty(&'a mut Dirty),
    #[cfg(all(feature = "desktop", not(target_arch = "wasm32")))]
    Writes(&'a mut Vec<Span>),
}

impl MemoryChanges<'_> {
    pub(crate) fn mark(&mut self, bank: Bank, start: usize, len: usize) {
        match self {
            Self::None => {}
            Self::Dirty(dirty) => dirty.mark(bank, start, len),
            #[cfg(all(feature = "desktop", not(target_arch = "wasm32")))]
            Self::Writes(spans) if len != 0 => {
                if let Some(last) = spans.last_mut()
                    && last.bank == bank
                    && last.start <= start + len
                    && start <= last.end
                {
                    last.start = last.start.min(start);
                    last.end = last.end.max(start + len);
                } else {
                    spans.push(Span {
                        bank,
                        start,
                        end: start + len,
                    });
                }
            }
            #[cfg(all(feature = "desktop", not(target_arch = "wasm32")))]
            Self::Writes(_) => {}
        }
    }
}

pub(crate) struct Span {
    bank: Bank,
    start: usize,
    end: usize,
}

/// The native shell supplies the executor. At most one quantum is in flight.
pub(crate) trait Executor: Send {
    fn submit(&mut self, job: Box<Quantum>) -> Result<(), String>;
    fn receive(&mut self) -> Result<Box<Quantum>, String>;
}

pub(crate) struct FastDsp {
    executor: Box<dyn Executor>,
    cycles: u64,
    mailbox_cycles: u64,
    mailbox_activity: Option<(u64, u8)>,
    end: Option<u64>,
    last_end: u64,
    // Holds the reusable job when idle or when a wait-only quantum needs no executor.
    exchange: Option<Box<Quantum>>,
    initialize: bool,
    consumed_mail: bool,
    mail_latch: [u16; 2],
    pending_writes: Vec<(usize, u16, u16)>,
}

impl FastDsp {
    #[cfg(any(test, all(feature = "desktop", not(target_arch = "wasm32"))))]
    pub(crate) fn new(executor: Box<dyn Executor>, cycles: u64, mailbox_cycles: u64) -> Self {
        Self {
            executor,
            cycles,
            mailbox_cycles: mailbox_cycles.min(cycles),
            mailbox_activity: None,
            end: None,
            last_end: 0,
            exchange: Some(Box::default()),
            initialize: true,
            consumed_mail: false,
            mail_latch: [0; 2],
            pending_writes: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn end_at(&mut self, end: u64) {
        self.end = Some(end);
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        self.end
    }

    pub(super) fn mailbox_latch(&self) -> Option<[u16; 2]> {
        self.end.map(|_| self.mail_latch)
    }

    pub(crate) fn idle(&self) -> bool {
        self.end.is_none()
    }

    pub(crate) fn last_end(&self) -> u64 {
        self.last_end
    }

    pub(crate) fn reset_memory(&mut self, last_end: u64) {
        self.initialize = true;
        self.last_end = last_end;
        self.mailbox_activity = None;
    }

    fn recent_requests(&self, time: u64) -> u8 {
        self.mailbox_activity
            .filter(|&(end, _)| {
                time.saturating_sub(end) <= self.cycles.saturating_mul(MAIL_BURST_GAP_QUANTA)
            })
            .map_or(0, |(_, requests)| requests)
    }

    fn quantum_cycles(&self, time: u64) -> u64 {
        if self.recent_requests(time) >= MAIL_BURST_REQUESTS {
            self.mailbox_cycles
        } else {
            self.cycles
        }
    }

    fn record_mailbox_activity(&mut self, end: u64) {
        let requests = self.recent_requests(end);
        self.mailbox_activity = Some((end, (requests + 1).min(MAIL_BURST_REQUESTS)));
    }
}

#[derive(Default)]
pub(crate) struct Quantum {
    dsp: Dsp,
    // The shadow banks travel with the job, so each dirty page crosses once.
    banks: [Vec<u8>; 3],
    writes: Vec<Span>,
    messages: Logs,
    end: u64,
    old_mail: bool,
    irq_start: u64,
    switch_at: Option<u64>,
}

#[derive(Default)]
struct Logs(Vec<String>);

impl Host for Logs {
    fn log(&mut self, line: &str) {
        self.0.push(line.into());
    }
}

#[cfg(all(feature = "desktop", not(target_arch = "wasm32")))]
impl Quantum {
    pub(crate) fn run(&mut self, cancelled: impl Fn() -> bool) {
        let [ram, mem2, aux] = &mut self.banks;
        let profile = if mem2.is_empty() {
            crate::Profile::GameCube
        } else {
            crate::Profile::Wii
        };
        std::mem::swap(aux, &mut self.dsp.aux);
        let mut cx = Context {
            time: self.end,
            // Processor steps do not schedule device events in a quantum.
            hz: 0,
            ram,
            mem2,
            services: &Services::default(),
            report: &mut None,
            cpu: &crate::Cpu::default(),
            profile,
            host: &mut self.messages,
            render_output: &mut None,
            reservation: &mut None,
            memory_changes: MemoryChanges::Writes(&mut self.writes),
            yield_requested: false,
            launch: None,
            launch_disc: None,
            format_refused: None,
            stm_stop: None,
        };
        (_, self.switch_at) = self.dsp.sync_steps::<true>(&mut cx, cancelled);
        std::mem::swap(aux, &mut self.dsp.aux);
    }
}

impl Dsp {
    pub(in crate::hw) fn advance_quantum(
        &mut self,
        cx: &mut Context<'_>,
        launch: bool,
        rate: u32,
    ) -> Result<(), String> {
        let Some(mut fast) = self.fast.take() else {
            return Ok(());
        };
        let result = (|| {
            if !launch && fast.end.is_some() {
                self.finish_quantum(&mut fast, cx, rate)?;
            }
            if launch && fast.end.is_none() && self.running_program() && self.next_step.is_some() {
                self.start_quantum(&mut fast, cx)?;
            }
            Ok(())
        })();
        self.fast = Some(fast);
        if result.is_err() {
            self.program = Program::Stopped;
            self.next_step = None;
            self.clear_wait();
        }
        result
    }

    fn start_quantum(&mut self, fast: &mut FastDsp, cx: &mut Context<'_>) -> Result<(), String> {
        let start = cx.time.max(fast.last_end);
        let Some(step) = processor::next_cycle(start) else {
            return Ok(());
        };
        let Some(end) = step.checked_add(fast.quantum_cycles(start) - processor::PERIOD) else {
            return Ok(());
        };
        if end == u64::MAX {
            return Ok(());
        }
        let mut job = fast
            .exchange
            .take()
            .expect("idle DSP executor has an exchange buffer");
        self.invalidate_horizon();
        job.end = end;
        let old_mail = self.from_dsp.front().copied();
        job.old_mail = old_mail.is_some();
        let dsp = &mut job.dsp;
        dsp.from_dsp.clear();
        dsp.from_dsp.extend(old_mail);
        dsp.last_mail = self.last_mail;
        fast.mail_latch = [self.to_high, self.to_low];
        dsp.to_high = self.to_high;
        dsp.to_low = self.to_low;
        dsp.to_dsp = self.to_dsp;
        dsp.control = self.control;
        dsp.program = self.program;
        dsp.core = self.core.take();
        dsp.registers = std::mem::take(&mut self.registers);
        dsp.execution = std::mem::take(&mut self.execution);
        job.irq_start = dsp.execution.dsp_interrupts_sent;
        dsp.next_step = self.next_step;
        dsp.wait_period = self.wait_period;
        dsp.wait_counts_as_execution = self.wait_counts_as_execution;
        if dsp.retire_quantum_wait(end) {
            // The proven wait reads only DSP registers frozen for this quantum.
            // Leave dirty pages alone until an instruction could use worker RAM.
            fast.exchange = Some(job);
        } else {
            cx.resolve_all_copies();
            let ram = [&*cx.ram, &*cx.mem2, self.aux.as_slice()];
            if let MemoryChanges::Dirty(dirty) = &mut cx.memory_changes {
                if std::mem::take(&mut fast.initialize) {
                    job.banks = ram.map(<[u8]>::to_vec);
                    dirty.clear();
                } else {
                    dirty.copy_to_worker(ram, &mut job.banks);
                }
            }
            fast.executor.submit(job)?;
        }
        fast.end = Some(end);
        Ok(())
    }

    fn finish_quantum(
        &mut self,
        fast: &mut FastDsp,
        cx: &mut Context<'_>,
        rate: u32,
    ) -> Result<(), String> {
        let end = fast
            .end
            .take()
            .expect("an in-flight quantum has a deadline");
        let mut job = if let Some(job) = fast.exchange.take() {
            job
        } else {
            // The machine executes concurrently until the boundary wait.
            cx.host.dsp_work(true);
            let result = fast.executor.receive();
            cx.host.dsp_work(false);
            result?
        };
        // These bytes are already in the worker's shadow. If a CPU write dirtied
        // the same page, its patch includes the winning DSP bytes.
        for &Span { bank, start, end } in &job.writes {
            if bank != Bank::Aux {
                cx.resolve_copies(bank.base() + start as u32, end - start);
            }
        }
        let changes = std::mem::replace(&mut cx.memory_changes, MemoryChanges::None);
        for Span { bank, start, end } in job.writes.drain(..) {
            let bytes = &job.banks[bank as usize][start..end];
            if bank == Bank::Aux {
                self.aux[start..end].copy_from_slice(bytes);
            } else {
                cx.write_ram(bank.base() + start as u32, bytes);
            }
        }
        cx.memory_changes = changes;
        for line in job.messages.0.drain(..) {
            cx.host.log(&line);
        }

        let dsp = &mut job.dsp;
        if job.old_mail {
            dsp.from_dsp.pop_front();
        }
        self.from_dsp.append(&mut dsp.from_dsp);
        self.to_high = dsp.to_high;
        self.to_low = dsp.to_low;
        self.to_dsp = dsp.to_dsp;
        if dsp.execution.dsp_interrupts_sent > job.irq_start {
            self.control |= super::DSP_IRQ;
        }
        self.control |= dsp.control & HALT;
        self.program = dsp.program;
        self.core = dsp.core.take();
        self.registers = std::mem::take(&mut dsp.registers);
        dsp.execution.dsp_mail_taken += self.execution.dsp_mail_taken;
        dsp.execution.dsp_interrupts_cleared += self.execution.dsp_interrupts_cleared;
        self.execution = std::mem::take(&mut dsp.execution);
        self.next_step = dsp.next_step;
        if !std::mem::take(&mut fast.consumed_mail) {
            self.wait_period = dsp.wait_period;
            self.wait_counts_as_execution = dsp.wait_counts_as_execution;
        } else {
            self.clear_wait();
        }
        if let Some(at) = job.switch_at.take() {
            let time = std::mem::replace(&mut cx.time, at);
            if let Some(mut core) = self.core.take() {
                self.switch_program(&mut core, cx);
                self.core = Some(core);
            }
            cx.time = time;
            if self.play_program.is_none() {
                self.next_step = processor::next_cycle(end);
            }
        }
        if matches!(self.program, Program::Loader) {
            self.loader = Default::default();
        }
        self.schedule_program(cx);
        let mail_sent = self.execution.cpu_mail_sent;
        for (offset, mask, bits) in fast.pending_writes.drain(..) {
            self.write_half(offset, mask, bits, cx, rate);
            self.clear_wait();
        }
        if self.execution.cpu_mail_sent > mail_sent {
            // A serialized request/reply sequence can spend most of its guest time
            // waiting for publication. Shorten upcoming quanta during sustained
            // CPU mailbox traffic, keeping each exchange at a quantum boundary.
            fast.record_mailbox_activity(end);
        }
        fast.exchange = Some(job);
        Ok(())
    }

    pub(super) fn acknowledge_fast_mail(&mut self) {
        if let Some(fast) = &mut self.fast {
            fast.consumed_mail = fast.end.is_some();
        }
    }

    pub(super) fn defer_write(&mut self, offset: usize, mask: u16, bits: u16) -> bool {
        let Some(fast) = self.fast.as_mut().filter(|fast| fast.end.is_some()) else {
            return false;
        };
        match offset {
            0x00 | 0x02 => {
                fast.pending_writes.push((offset, mask, bits));
                false
            }
            0x0a => {
                // Acknowledge the boundary's old IRQ state. An IRQ raised by the
                // running quantum will still be published when that quantum ends.
                let transitions = (mask & (HALT | SELECT)) | (bits & (INTERRUPT_DSP | RESET));
                if transitions != 0 {
                    fast.pending_writes
                        .push((offset, transitions, bits & transitions));
                }
                self.write_control_bits(mask & MASKS, bits & (STATUSES | MASKS));
                true
            }
            0x04 | 0x06 | 0x3a => true,
            _ => false,
        }
    }
}
