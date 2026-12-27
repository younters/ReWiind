//! Native DSP executor for the opt-in quantum scheduler (spec 05 section 9).

use crate::{
    Machine,
    hw::{
        DSP_STEP_CYCLES,
        quantum::{Executor, FastDsp, Quantum},
    },
    waits,
    waits::Phase,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
};

struct Worker {
    submit: Option<SyncSender<Box<Quantum>>>,
    result: Receiver<Box<Quantum>>,
    cancel: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Executor for Worker {
    fn submit(&mut self, job: Box<Quantum>) -> Result<(), String> {
        let sender = self.submit.as_ref().ok_or("DSP executor is closed")?;
        waits::send(sender, job, Phase::DspQueue)
            .map_err(|_| "DSP executor stopped accepting quanta".into())
    }

    fn receive(&mut self) -> Result<Box<Quantum>, String> {
        waits::recv(&self.result, Phase::DspQuantum)
            .map_err(|_| "DSP executor stopped before returning its quantum".into())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.submit.take();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

pub(super) fn attach(machine: &mut Machine, quantum_ms: f64) -> Result<(), String> {
    if !quantum_ms.is_finite() || quantum_ms <= 0.0 {
        return Err("DSP quantum must be positive finite milliseconds".into());
    }
    let to_cycles = |ms: f64| {
        let cycles = ((ms / 1000.0) * f64::from(machine.config.core_hz))
            .round()
            .max(DSP_STEP_CYCLES as f64) as u64;
        cycles - cycles % DSP_STEP_CYCLES
    };
    let cycles = to_cycles(quantum_ms);
    let mailbox_cycles = to_cycles(0.1);
    let (submit, jobs) = mpsc::sync_channel::<Box<Quantum>>(1);
    let (completed, result) = mpsc::sync_channel(1);
    let cancel = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::clone(&cancel);
    let join = thread::Builder::new()
        .name("alchemii-dsp".into())
        .spawn(move || {
            while let Ok(mut job) = jobs.recv() {
                if cancelled.load(Ordering::Relaxed) {
                    break;
                }
                job.run(|| cancelled.load(Ordering::Relaxed));
                if completed.send(job).is_err() {
                    break;
                }
            }
        })
        .map_err(|error| format!("could not start DSP executor: {error}"))?;
    let worker = Worker {
        submit: Some(submit),
        result,
        cancel,
        join: Some(join),
    };
    if let Some(hardware) = &mut machine.hardware {
        hardware.rollback_dsp_trial();
    }
    machine.attach_fast_dsp(FastDsp::new(Box::new(worker), cycles, mailbox_cycles))
}
