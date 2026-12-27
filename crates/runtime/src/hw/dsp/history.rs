//! Deferred private-state reconstruction for independent AX execution.
use super::*;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

pub(super) struct Input {
    addr: u32,
    offset: usize,
    bytes: Arc<[u8]>,
}

enum Change {
    Write(u32, u8, u32),
    Drain,
    Aux(usize, Vec<u8>),
}

#[derive(Serialize, Deserialize)]
pub(super) struct History {
    initial: Option<Box<Dsp>>,
    #[cfg(not(target_arch = "wasm32"))]
    #[serde(skip)]
    pending: Option<std::thread::JoinHandle<Box<Dsp>>>,
    #[serde(skip)]
    started_at: u64,
    #[serde(skip)]
    saved_bytes: usize,
    #[serde(skip)]
    inputs: VecDeque<Input>,
    #[serde(skip)]
    changes: Vec<(u64, Change)>,
    #[serde(skip)]
    last_inputs: HashMap<(u32, usize), Arc<[u8]>>,
}

impl History {
    pub(super) fn new(dsp: &Dsp, core: &Core, cycle: u64) -> Self {
        let initial = Dsp {
            core: Some(Box::new(core.clone())),
            aux: dsp.aux.clone(),
            registers: dsp.registers.clone(),
            program: Program::Executing,
            control: dsp.control,
            next_step: Some(cycle + processor::PERIOD),
            to_dsp: dsp.to_dsp,
            to_high: dsp.to_high,
            to_low: dsp.to_low,
            last_mail: dsp.last_mail,
            from_dsp: dsp.from_dsp.clone(),
            ..Dsp::default()
        };
        Self::from_state(Box::new(initial), cycle)
    }

    pub(super) fn from_state(initial: Box<Dsp>, time: u64) -> Self {
        Self {
            initial: Some(initial),
            #[cfg(not(target_arch = "wasm32"))]
            pending: None,
            started_at: time,
            inputs: VecDeque::new(),
            saved_bytes: 0,
            changes: vec![],
            last_inputs: HashMap::new(),
        }
    }

    pub(super) fn restore_aux(&mut self, aux: &[u8]) {
        if let Some(initial) = &mut self.initial {
            initial.aux = aux.to_vec();
        }
    }

    pub(super) fn sample(
        &mut self,
        cx: &Context<'_>,
        addr: u32,
        offset: usize,
        len: usize,
        relax_delay: bool,
    ) {
        let addr = addr & cx.main_address_mask();
        let sample = cx.read_ram(addr, len).expect("validated native DMA range");
        let mut replaced = None;
        if relax_delay && offset == 0xb80 && len == 192 && sample[0x36..0x38] != [0, 0] {
            replaced = Some(sample.to_vec());
            replaced.as_mut().expect("replacement was initialized")[0x36..0x38].fill(0);
        }
        if relax_delay && offset == 0x3c0 && len == 128 {
            // Only applied update records contribute to the reconstructed delay-off list.
            // The guest's original bytes and the native voice writeback stay intact.
            {
                // A mid-voice save can leave the read in the checkpoint instead of the journal.
                let mut counts: [usize; 5] = std::array::from_fn(|i| {
                    let word = 0x22 + i;
                    usize::from(
                        if let Some(voice) =
                            self.inputs.back().filter(|input| input.offset == 0xb80)
                        {
                            u16::from_be_bytes(voice.bytes.as_chunks::<2>().0[word])
                        } else {
                            self.initial
                                .as_ref()
                                .and_then(|initial| initial.core.as_ref())
                                .map_or(0, |core| core.data_memory()[0xb80 + word])
                        },
                    )
                });
                let mut at = 0;
                for i in 0..5 {
                    let end = (at + counts[i]).min(len / 4);
                    for j in at..end {
                        let pos = j * 4;
                        let dst = u16::from_be_bytes([sample[pos], sample[pos + 1]]);
                        let value = u16::from_be_bytes([sample[pos + 2], sample[pos + 3]]);
                        match dst {
                            0x1b if value != 0 => replaced.get_or_insert_with(|| sample.to_vec())
                                [pos + 2..pos + 4]
                                .fill(0),
                            0x22..=0x26 => counts[usize::from(dst - 0x22)] = usize::from(value),
                            _ => {}
                        }
                    }
                    at = end;
                }
            }
        }
        let bytes = replaced.as_deref().unwrap_or(sample);
        let entry = self.last_inputs.entry((addr, len)).or_insert_with(|| {
            self.saved_bytes += bytes.len();
            Arc::from(bytes)
        });
        if entry.as_ref() != bytes {
            self.saved_bytes += bytes.len();
            *entry = Arc::from(bytes);
        }
        let bytes = Arc::clone(entry);
        self.inputs.push_back(Input {
            addr,
            offset,
            bytes,
        });
    }
    pub(super) fn register(&mut self, time: u64, address: u32, width: u8, value: u32) {
        self.changes
            .push((time, Change::Write(address, width, value)));
    }
    pub(super) fn drain(&mut self, time: u64) {
        self.changes.push((time, Change::Drain));
    }
    pub(super) fn aux(&mut self, time: u64, address: usize, bytes: &[u8]) {
        self.saved_bytes += bytes.len();
        self.changes
            .push((time, Change::Aux(address, bytes.to_vec())));
    }

    /// Replace the input journal with a private processor checkpoint periodically.
    /// Vec capacities account for the retained events even for shared input bytes.
    pub(super) fn needs_checkpoint(&self, time: u64, hz: u32) -> bool {
        time.saturating_sub(self.started_at) >= u64::from(hz) / 2
            || self.saved_bytes
                + self.inputs.capacity() * std::mem::size_of::<Input>()
                + self.changes.capacity() * std::mem::size_of::<(u64, Change)>()
                >= 128 * 1024 * 1024
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn checkpoint(mut self, time: u64, hz: u32) -> Box<Self> {
        // Only one replay may be in flight. Resolve the previous segment before
        // dispatching another one, so saving never waits for the whole route.
        self.finish_checkpoint();
        // On thread creation failure the caller still owns the boxed journal.
        let job = Arc::new(std::sync::Mutex::new(Some(self)));
        let worker = Arc::clone(&job);
        let handle = std::thread::Builder::new()
            .name("ax-checkpoint".into())
            .spawn(move || {
                let history = worker
                    .lock()
                    .expect("checkpoint lock")
                    .take()
                    .expect("checkpoint consumed once");
                history.recover(time, hz)
            });
        match handle {
            Ok(pending) => Box::new(Self {
                initial: None,
                pending: Some(pending),
                started_at: time,
                saved_bytes: 0,
                inputs: VecDeque::new(),
                changes: vec![],
                last_inputs: HashMap::new(),
            }),
            Err(_) => {
                let history = job
                    .lock()
                    .expect("checkpoint lock")
                    .take()
                    .expect("checkpoint consumed once");
                Box::new(Self::from_state(history.recover(time, hz), time))
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn checkpoint(self, time: u64, hz: u32) -> Box<Self> {
        Box::new(Self::from_state(self.recover(time, hz), time))
    }

    fn finish_checkpoint(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pending) = self.pending.take() {
            #[cfg(feature = "desktop")]
            let finished = if pending.is_finished() {
                pending.join()
            } else {
                crate::waits::measure(crate::waits::Phase::AxCheckpoint, || pending.join())
            };
            #[cfg(not(feature = "desktop"))]
            let finished = pending.join();
            self.initial = Some(finished.expect("AX checkpoint worker panicked"));
        }
    }

    pub(super) fn recover(mut self, time: u64, hz: u32) -> Box<Dsp> {
        self.finish_checkpoint();
        let mut dsp = self
            .initial
            .take()
            .expect("AX journal owns a private checkpoint");
        dsp.replay_inputs = Some(self.inputs);
        private_context(hz, |cx| {
            for (cycle, change) in self
                .changes
                .into_iter()
                .take_while(|(cycle, _)| *cycle <= time)
            {
                cx.time = cycle;
                dsp.sync(cx);
                match change {
                    Change::Write(addr, width, value) => {
                        dsp.write(addr, width, value, cx, 32000);
                    }
                    Change::Drain => {
                        dsp.read(6, 2);
                    }
                    Change::Aux(start, bytes) => {
                        dsp.aux[start..start + bytes.len()].copy_from_slice(&bytes)
                    }
                }
            }
            cx.time = time;
            dsp.sync(cx);
        });
        dsp.replay_inputs = None;
        dsp
    }
}

fn private_context<R>(hz: u32, work: impl FnOnce(&mut Context<'_>) -> R) -> R {
    let mut cx = Context {
        time: 0,
        hz,
        ram: &mut [],
        mem2: &mut [],
        services: &crate::hw::Services::default(),
        report: &mut None,
        cpu: &crate::Cpu::default(),
        profile: crate::Profile::GameCube,
        host: &mut crate::hw::SilentHost,
        render_output: &mut None,
        reservation: &mut None,
        memory_changes: quantum::MemoryChanges::None,
        yield_requested: false,
        launch: None,
        launch_disc: None,
        format_refused: None,
        stm_stop: None,
    };
    work(&mut cx)
}

pub(super) struct SampleWatch {
    start: usize,
    changed: Vec<bool>,
    hit: std::cell::Cell<bool>,
}
impl SampleWatch {
    pub(super) fn read(&self, addr: usize) {
        if addr
            .checked_sub(self.start)
            .is_some_and(|i| self.changed.get(i) == Some(&true))
        {
            self.hit.set(true);
        }
    }
}

/// Check only the unretired portion of the current voice on a private processor.
/// A voice makes no main-memory reads from the update-area DMA through writeback.
pub(super) fn pending_sample_read(
    state: &mut Dsp,
    start: usize,
    incoming: &[u8],
    deadline: u64,
    hz: u32,
) -> bool {
    let changed = state.aux[start..start + incoming.len()]
        .iter()
        .zip(incoming)
        .map(|(old, new)| old != new)
        .collect();
    let mut probe = Dsp {
        core: state.core.clone(),
        registers: state.registers.clone(),
        aux: std::mem::take(&mut state.aux),
        control: state.control,
        program: Program::Executing,
        next_step: state.next_step,
        to_high: state.to_high,
        to_low: state.to_low,
        to_dsp: state.to_dsp,
        from_dsp: state.from_dsp.clone(),
        replay_inputs: Some(VecDeque::new()),
        sample_watch: Some(SampleWatch {
            start,
            changed,
            hit: std::cell::Cell::new(false),
        }),
        ..Dsp::default()
    };
    private_context(hz, |cx| {
        cx.time = deadline;
        probe.sync(cx);
    });
    state.aux = probe.aux;
    probe
        .sample_watch
        .expect("probe installed a sample watch")
        .hit
        .get()
}

pub(super) fn replay_transfer(
    queue: &mut VecDeque<Input>,
    cx: &Context<'_>,
    addr: u32,
    offset: u16,
    len: u16,
    words: &mut [u16],
    write: bool,
) -> usize {
    let start = usize::from(offset);
    let n = usize::from(len)
        .next_multiple_of(4)
        .min(words.len().saturating_sub(start) * 2);
    if write || n == 0 {
        return n;
    }

    // A late voice update can change the interpreter's private timing.
    // Consume matching transfers in order. If it asks for a read the
    // native list never issued, leave local memory intact and suppress
    // the transfer rather than publishing to the live bus during replay.
    let addr = addr & cx.main_address_mask();
    let Some(input) = queue
        .front()
        .filter(|input| (input.addr, input.offset, input.bytes.len()) == (addr, start, n))
    else {
        return 0;
    };
    for (dst, bytes) in words[start..][..n / 2]
        .iter_mut()
        .zip(input.bytes.as_chunks::<2>().0)
    {
        *dst = u16::from_be_bytes(*bytes);
    }
    queue.pop_front();
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_dma_survives_a_shifted_cycle_and_an_unrecorded_read() {
        private_context(486_000_000, |cx| {
            let native_cycle = 60;
            let mut journal = VecDeque::from([Input {
                addr: 0x100,
                offset: 1,
                bytes: Arc::from([0x12, 0x34, 0x56, 0x78]),
            }]);
            let mut words = [0; 3];
            cx.time = native_cycle + 1;
            assert_eq!(
                replay_transfer(&mut journal, cx, 0x200, 1, 4, &mut words, false),
                0
            );
            assert_eq!(words, [0; 3]);
            assert_eq!(
                replay_transfer(&mut journal, cx, 0x100, 1, 4, &mut words, false),
                4
            );
            assert_eq!(words, [0, 0x1234, 0x5678]);
            assert!(journal.is_empty());
        });
    }
}
