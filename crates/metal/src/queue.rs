//! Serial tracking on the graphics thread (`zig/gfx/metal/queue.zig`).
//!
//! Command buffers hold unretained references: the queue keeps every object a submission
//! uses alive by retiring it at a serial, and releases it once that serial completes. Metal
//! command status also retires failed command buffers, which might never reach their encoded
//! event signal.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandQueue as _, MTLDevice as _, MTLEvent,
    MTLSharedEvent,
};

use crate::Serial;
use crate::device::{Device, Error};

pub type CommandBuffer = ProtocolObject<dyn MTLCommandBuffer>;
pub type SharedEvent = ProtocolObject<dyn MTLSharedEvent>;

/// `MTLCommandBufferErrorOutOfMemory`.
const ERROR_OUT_OF_MEMORY: isize = 8;

/// Signalled once by the thread that commits a command buffer it was handed (the presenter),
/// so the graphics thread never waits on a buffer that was not committed yet: Metal
/// validation requires commit to finish before a CPU wait.
#[derive(Default)]
pub struct Commit {
    committed: Mutex<bool>,
    changed: Condvar,
}

impl Commit {
    pub fn signal(&self) {
        let mut committed = self.committed.lock().unwrap_or_else(|e| e.into_inner());
        *committed = true;
        self.changed.notify_all();
    }

    pub fn wait(&self) {
        let mut committed = self.committed.lock().unwrap_or_else(|e| e.into_inner());
        while !*committed {
            committed = self
                .changed
                .wait(committed)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct Pending {
    serial: Serial,
    command: Retained<CommandBuffer>,
    commit: Option<Arc<Commit>>,
    /// What it did and how many passes it had, for [`crate::timing`].
    work: (&'static str, u32),
}

pub struct Queue {
    device: Device,
    event: Retained<SharedEvent>,
    pending: VecDeque<Pending>,
    retired: Vec<(Serial, Box<dyn Any>)>,
    /// The last serial handed out.
    pub submitted: Serial,
    /// Every serial up to this one has completed.
    pub done: Serial,
    /// Sticky for this device: reads and fences at or after it fail.
    pub failed_at: Option<Serial>,
    errors: Vec<(Serial, Error)>,
    /// What the next tracked command buffer does ([`crate::timing`]).
    pub(crate) work: (&'static str, u32),
    timing: Option<std::io::BufWriter<std::fs::File>>,
}

impl Queue {
    pub fn new(device: &Device) -> Result<Queue, Error> {
        let event = device
            .device
            .newSharedEvent()
            .ok_or_else(|| Error::Internal("no Metal shared event".into()))?;
        Ok(Queue {
            device: device.clone(),
            event,
            pending: VecDeque::new(),
            retired: Vec::new(),
            submitted: 0,
            done: 0,
            failed_at: None,
            errors: Vec::new(),
            work: ("other", 0),
            timing: crate::timing::open(),
        })
    }

    /// A new command buffer that does not retain what it references.
    pub fn command_buffer(&self) -> Retained<CommandBuffer> {
        // SAFETY: the queue retires every object a submission references at that
        // submission's serial (`retire`), so none is freed while the GPU can use it.
        unsafe { self.device.queue.commandBufferWithUnretainedReferences() }
            .expect("Metal could not create a command buffer")
    }

    /// Encodes the signal of `serial` at the end of `command`. The final command buffer of
    /// a submission signals its serial.
    pub fn signal(&self, command: &CommandBuffer, serial: Serial) {
        command.encodeSignalEvent_value(
            ProtocolObject::<dyn MTLEvent>::from_ref(&*self.event),
            serial,
        );
    }

    /// The event every submission signals, for the presenter thread.
    pub fn event(&self) -> Retained<SharedEvent> {
        self.event.clone()
    }

    /// Hands out the next serial.
    pub fn next_serial(&mut self) -> Serial {
        self.submitted += 1;
        self.submitted
    }

    /// Watches `command`, committed (or to be committed by whoever holds `commit`) for
    /// `serial`. A submission may have two buffers at one serial; only the last retires it.
    pub fn track(
        &mut self,
        command: Retained<CommandBuffer>,
        serial: Serial,
        commit: Option<Arc<Commit>>,
    ) {
        self.pending.push_back(Pending {
            serial,
            command,
            commit,
            work: std::mem::replace(&mut self.work, ("other", 0)),
        });
    }

    /// Signals `serial`, tracks and commits `command`: one ordinary submission.
    pub fn commit(&mut self, command: Retained<CommandBuffer>, serial: Serial) {
        self.signal(&command, serial);
        command.commit();
        self.track(command, serial, None);
    }

    /// Waits for a pending, ordinary submission and reports its GPU duration.
    pub(crate) fn submission_gpu_seconds(&self, serial: Serial) -> Option<f64> {
        let pending = self.pending.iter().find(|p| p.serial == serial)?;
        if pending.commit.is_some() {
            return None;
        }
        // SAFETY: ordinary submissions are committed before they are tracked. Metal
        // exposes the two GPU timestamps after the command buffer completes.
        unsafe {
            pending.command.waitUntilCompleted();
            if pending.command.status() != MTLCommandBufferStatus::Completed {
                return None;
            }
            Some(pending.command.GPUEndTime() - pending.command.GPUStartTime())
        }
    }

    /// Keeps `object` alive until `serial` completes.
    pub fn retire<T: Any>(&mut self, object: T, serial: Serial) {
        if serial > self.done {
            self.retired.push((serial, Box::new(object)));
        }
    }

    /// Retires finished command buffers in order, blocking for those up to `through`.
    pub fn reap(&mut self, through: Serial) {
        while let Some(p) = self.pending.front() {
            if p.serial <= through {
                if let Some(commit) = &p.commit
                    && p.command.status().0 < MTLCommandBufferStatus::Committed.0
                {
                    commit.wait();
                }
                // SAFETY: the buffer is committed (checked above for handed-over buffers).
                unsafe { p.command.waitUntilCompleted() };
            }
            let status = p.command.status();
            if status.0 < MTLCommandBufferStatus::Completed.0 {
                break;
            }
            // Both retirement paths call waitUntilCompleted exactly once: it waits for the
            // command buffer's completion handlers to return, which a status probe alone
            // cannot establish.
            if p.serial > through {
                // SAFETY: the buffer has completed, so it was committed.
                unsafe { p.command.waitUntilCompleted() };
            }
            if status == MTLCommandBufferStatus::Error {
                self.failed_at.get_or_insert(p.serial);
                // SAFETY: a property read on a completed command buffer.
                let error = unsafe { p.command.error() };
                let (code, message) = match error {
                    Some(error) => (error.code(), error.localizedDescription().to_string()),
                    None => (0, "Metal command buffer failed".to_string()),
                };
                self.errors.push((
                    p.serial,
                    if code == ERROR_OUT_OF_MEMORY {
                        Error::OutOfMemory(message)
                    } else {
                        Error::Internal(message)
                    },
                ));
            }
            if let Some(out) = &mut self.timing {
                crate::timing::record(out, p.serial, p.work, &p.command);
            }
            let serial = p.serial;
            self.pending.pop_front();
            if self
                .pending
                .front()
                .is_none_or(|next| next.serial != serial)
            {
                self.done = serial;
            }
        }
        let done = self.done;
        self.retired.retain(|(serial, _)| *serial > done);
    }

    /// The last pending command buffer at or before `serial`, with the gate of a buffer the
    /// presenter has yet to commit: waiting for it outside the executor's lock lets other
    /// threads keep submitting (buffers on one queue complete in order).
    pub fn blocker(
        &self,
        serial: Serial,
    ) -> Option<(Retained<CommandBuffer>, Option<Arc<Commit>>)> {
        self.pending
            .iter()
            .take_while(|p| p.serial <= serial)
            .last()
            .map(|p| (p.command.clone(), p.commit.clone()))
    }

    /// Blocks until `serial` has completed.
    pub fn wait(&mut self, serial: Serial) {
        assert!(
            serial <= self.submitted,
            "Metal wait for unsubmitted serial"
        );
        self.reap(serial);
    }

    pub fn completed(&mut self) -> Serial {
        self.reap(0);
        self.done
    }

    /// Whether `serial`'s submission (or an earlier one) failed.
    pub fn failed(&self, serial: Serial) -> bool {
        self.failed_at.is_some_and(|at| at <= serial)
    }

    /// Command buffer failures since the last call, with their serials.
    pub fn take_errors(&mut self) -> Vec<(Serial, Error)> {
        std::mem::take(&mut self.errors)
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        let submitted = self.submitted;
        self.reap(submitted);
    }
}
