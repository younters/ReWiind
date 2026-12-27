//! Native machine-thread waits. Only channel operations that missed the immediate path
//! and joins of workers still running enter a wait phase or consult the clock.

#[derive(Clone, Copy)]
pub(crate) enum Phase {
    GpuQueue,
    GpuCopy,
    GpuEfb,
    Gpu,
    DspQueue,
    DspQuantum,
    AxCheckpoint,
}

const WAITS: [(Phase, &str); 7] = [
    (Phase::GpuQueue, "gpu_queue_wait"),
    (Phase::GpuCopy, "gpu_copy_wait"),
    (Phase::GpuEfb, "gpu_efb_wait"),
    (Phase::Gpu, "gpu_wait"),
    (Phase::DspQueue, "dsp_queue_wait"),
    (Phase::DspQuantum, "dsp_quantum_wait"),
    (Phase::AxCheckpoint, "ax_checkpoint_wait"),
];
use std::{
    cell::RefCell,
    sync::mpsc::{Receiver, RecvError, SendError, SyncSender, TryRecvError, TrySendError},
    time::Instant,
};

#[derive(Clone, Copy, Default)]
struct Total {
    count: u64,
    ns: u128,
}

thread_local! {
    static TOTALS: RefCell<Option<[Total; WAITS.len()]>> = const { RefCell::new(None) };
}

pub(crate) struct Statistics {
    started: Option<Instant>,
}

impl Statistics {
    pub(crate) fn start(enabled: bool) -> Self {
        let started = enabled.then(Instant::now);
        if enabled {
            TOTALS.replace(Some([Total::default(); WAITS.len()]));
        }
        Self { started }
    }

    pub(crate) fn print(self) {
        let Some(started) = self.started else { return };
        let wall_ns = started.elapsed().as_nanos();
        eprintln!("machine_wall_ns={wall_ns}");
        let totals = TOTALS.take().expect("wait statistics started");
        for (phase, name) in WAITS {
            let Total { count, ns } = totals[phase as usize];
            eprintln!("wait_{name}_count={count} wait_{name}_ns={ns}");
        }
    }
}

impl Drop for Statistics {
    fn drop(&mut self) {
        if self.started.is_some() {
            TOTALS.take();
        }
    }
}

#[cold]
pub(crate) fn measure<T>(phase: Phase, block: impl FnOnce() -> T) -> T {
    let started = TOTALS
        .with(|totals| totals.borrow().is_some())
        .then(Instant::now);
    let result = block();
    if let Some(started) = started {
        let ns = started.elapsed().as_nanos();
        TOTALS.with(|totals| {
            if let Some(all) = totals.borrow_mut().as_mut() {
                let total = &mut all[phase as usize];
                total.count += 1;
                total.ns += ns;
            }
        });
    }
    result
}

pub(crate) fn send<T>(sender: &SyncSender<T>, value: T, phase: Phase) -> Result<(), SendError<T>> {
    match sender.try_send(value) {
        Ok(()) => Ok(()),
        Err(TrySendError::Disconnected(value)) => Err(SendError(value)),
        Err(TrySendError::Full(value)) => measure(phase, || sender.send(value)),
    }
}

pub(crate) fn recv<T>(receiver: &Receiver<T>, phase: Phase) -> Result<T, RecvError> {
    match receiver.try_recv() {
        Ok(value) => Ok(value),
        Err(TryRecvError::Disconnected) => Err(RecvError),
        Err(TryRecvError::Empty) => measure(phase, || receiver.recv()),
    }
}
