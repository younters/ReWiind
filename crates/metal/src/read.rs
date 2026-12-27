//! Read slots: shared buffers that a submission copies texture regions into, answered in
//! place once its serial completes (`zig/gfx/metal/backend.zig` read slots).

use crate::Serial;
use crate::device::{Device, Error};
use crate::queue::Queue;
use crate::rings::Buffer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadState {
    /// Never read into.
    Idle,
    Pending,
    Ready,
    Failed,
}

pub struct ReadSlot {
    buffer: Option<Buffer>,
    size: u32,
    serial: Serial,
}

impl ReadSlot {
    /// A slot of `size` bytes. A slot whose allocation failed reads as failed.
    pub fn new(device: &Device, size: u32) -> (ReadSlot, Option<Error>) {
        let buffer = Buffer::create(device, size as usize);
        let error = buffer
            .is_none()
            .then(|| Error::OutOfMemory("Metal readback buffer allocation failed".into()));
        (
            ReadSlot {
                buffer,
                size,
                serial: 0,
            },
            error,
        )
    }

    pub fn size(&self) -> u32 {
        self.size
    }

    pub fn buffer(&self) -> Option<&Buffer> {
        self.buffer.as_ref()
    }

    /// The serial of the last submission that reads into this slot.
    pub fn serial(&self) -> Serial {
        self.serial
    }

    /// Marks the slot as written by submission `serial`. Panics while an earlier read is
    /// still in flight.
    pub fn begin(&mut self, serial: Serial, done: Serial) {
        assert!(self.serial <= done, "Metal read slot already in use");
        self.serial = serial;
    }

    /// Forgets the last read: the slot reads as idle.
    pub fn reset(&mut self) {
        self.serial = 0;
    }

    pub fn state(&self, queue: &mut Queue) -> ReadState {
        if self.buffer.is_none() {
            return ReadState::Failed;
        }
        if self.serial == 0 {
            return ReadState::Idle;
        }
        queue.reap(0);
        if queue.done < self.serial {
            ReadState::Pending
        } else if queue.failed(self.serial) {
            ReadState::Failed
        } else {
            ReadState::Ready
        }
    }

    /// The slot's bytes in place when ready, else empty.
    pub fn bytes(&self, queue: &mut Queue) -> &[u8] {
        if self.state(queue) != ReadState::Ready {
            return &[];
        }
        let buffer = self.buffer.as_ref().expect("ready slot has a buffer");
        // SAFETY: the submission that wrote the buffer has completed, and the next one that
        // writes it needs `&mut self` (`begin`), so no GPU write overlaps this borrow.
        unsafe { buffer.bytes() }
    }

    /// Frees the slot once its last read completes.
    pub fn retire(self, queue: &mut Queue) {
        if let Some(buffer) = self.buffer {
            queue.retire(buffer.object, self.serial);
        }
    }
}
