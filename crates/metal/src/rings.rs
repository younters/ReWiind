//! Mapped shared-storage chunks (`zig/gfx/metal/rings.zig`). A list owns its reservations
//! while recording and hands them to its submission's serial; a chunk is reused once that
//! serial has completed.

use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLBuffer, MTLDevice as _, MTLResourceOptions};

use crate::Serial;
use crate::device::Device;
use crate::queue::Queue;

pub type MtlBuffer = ProtocolObject<dyn MTLBuffer>;

/// A shared-storage buffer and its CPU address.
pub struct Buffer {
    pub object: Retained<MtlBuffer>,
    contents: NonNull<u8>,
    len: usize,
}

impl Buffer {
    /// A shared buffer of `size` bytes (at least four are allocated).
    pub fn create(device: &Device, size: usize) -> Option<Buffer> {
        let object = device.device.newBufferWithLength_options(
            size.max(4),
            MTLResourceOptions::MTLResourceStorageModeShared,
        )?;
        let contents = object.contents().cast::<u8>();
        Some(Buffer {
            object,
            contents,
            len: size,
        })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The CPU address of byte `offset`.
    pub fn at(&self, offset: usize) -> NonNull<u8> {
        assert!(offset <= self.len, "Metal buffer offset out of range");
        // SAFETY: `offset` is within the allocation, checked above.
        unsafe { self.contents.add(offset) }
    }

    /// The buffer's bytes.
    ///
    /// # Safety
    ///
    /// No GPU work that writes this buffer may be in flight, and no `&mut` view may exist.
    pub unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: `contents` is valid for `len` bytes for the buffer's lifetime; the caller
        // excludes concurrent writers.
        unsafe { std::slice::from_raw_parts(self.contents.as_ptr(), self.len) }
    }
}

/// The rings a list reserves from: vertices, indices, uniforms and texture uploads.
pub const RINGS: usize = 4;

const CHUNK_SIZE: usize = 4 << 20;
const IDLE_BUDGET: usize = 48 << 20;

struct Chunk {
    buffer: Buffer,
    used: u32,
    serial: Serial,
    reserved: bool,
}

/// Memory reserved for the renderer to write once. `chunk` and `offset` name it in its list's
/// records; `ptr` is valid for `len` bytes until the list is submitted or released.
#[derive(Clone, Copy, Debug)]
pub struct Span {
    pub ptr: NonNull<u8>,
    pub len: usize,
    pub chunk: u32,
    pub offset: u32,
}

/// One list's chunks, per ring, in reservation order.
#[derive(Default)]
pub struct Reservation {
    chunks: [Vec<usize>; RINGS],
    submitted: bool,
}

#[derive(Default)]
pub struct Rings {
    chunks: Vec<Option<Chunk>>,
    allocated: usize,
    reservations: usize,
    /// Per ring, the chunk the last reservation wrote. The next list appends after its used
    /// bytes while earlier lists' GPU work may still read the bytes before them; the chunk's
    /// serial moves to the newest list. Without this every list took a whole chunk per ring
    /// for a few kilobytes and waited for the GPU once the idle budget was spent.
    current: [Option<usize>; RINGS],
}

impl Rings {
    /// Starts a list's reservation.
    pub fn open(&mut self) -> Reservation {
        self.reservations += 1;
        Reservation::default()
    }

    pub fn reserve(
        &mut self,
        device: &Device,
        queue: &mut Queue,
        reservation: &mut Reservation,
        ring: usize,
        size: u32,
        alignment: u32,
    ) -> Span {
        assert!(alignment.is_power_of_two(), "invalid Metal ring alignment");
        assert!(
            !reservation.submitted,
            "Metal ring reservation after list submission"
        );
        let local = &mut reservation.chunks[ring];
        if local.is_empty()
            && let Some(index) = self.current[ring]
            && let Some(chunk) = self.chunks[index].as_mut()
            && !chunk.reserved
        {
            let offset = u64::from(chunk.used).next_multiple_of(u64::from(alignment));
            if offset + u64::from(size) <= chunk.buffer.len() as u64 {
                let at = offset as u32;
                chunk.used = at + size;
                chunk.reserved = true;
                local.push(index);
                return Span {
                    ptr: chunk.buffer.at(at as usize),
                    len: size as usize,
                    chunk: 0,
                    offset: at,
                };
            }
        }
        if let Some(&index) = local.last() {
            let chunk = self.chunks[index]
                .as_mut()
                .expect("reserved Metal chunk was freed");
            let offset = u64::from(chunk.used).next_multiple_of(u64::from(alignment));
            if offset + u64::from(size) <= chunk.buffer.len() as u64 {
                let at = offset as u32;
                chunk.used = at + size;
                return Span {
                    ptr: chunk.buffer.at(at as usize),
                    len: size as usize,
                    chunk: (local.len() - 1) as u32,
                    offset: at,
                };
            }
        }
        let index = self.acquire(device, queue, size);
        let chunk = self.chunks[index].as_mut().expect("acquired Metal chunk");
        chunk.used = size;
        chunk.reserved = true;
        local.push(index);
        for current in &mut self.current {
            if *current == Some(index) {
                *current = None;
            }
        }
        self.current[ring] = Some(index);
        Span {
            ptr: chunk.buffer.at(0),
            len: size as usize,
            chunk: (local.len() - 1) as u32,
            offset: 0,
        }
    }

    fn acquire(&mut self, device: &Device, queue: &mut Queue, size: u32) -> usize {
        queue.reap(0);
        let mut oldest: Option<usize> = None;
        for (index, entry) in self.chunks.iter().enumerate() {
            let Some(chunk) = entry else { continue };
            if chunk.reserved || chunk.buffer.len() < size as usize {
                continue;
            }
            if chunk.serial <= queue.done {
                return index;
            }
            if oldest.is_none_or(|o| chunk.serial < self.chunks[o].as_ref().map_or(0, |c| c.serial))
            {
                oldest = Some(index);
            }
        }
        let capacity = CHUNK_SIZE.max(size as usize);
        if (self.allocated >= IDLE_BUDGET || capacity > IDLE_BUDGET - self.allocated)
            && let Some(index) = oldest
        {
            let serial = self.chunks[index].as_ref().map_or(0, |c| c.serial);
            queue.reap(serial);
            return index;
        }
        let buffer =
            Buffer::create(device, capacity).expect("Metal could not allocate a mapped ring chunk");
        self.allocated += capacity;
        let chunk = Chunk {
            buffer,
            used: 0,
            serial: 0,
            reserved: false,
        };
        if let Some(index) = self.chunks.iter().position(Option::is_none) {
            self.chunks[index] = Some(chunk);
            return index;
        }
        self.chunks.push(Some(chunk));
        self.chunks.len() - 1
    }

    /// Hands a submitted list's chunks to its serial.
    pub fn retire(&mut self, reservation: &mut Reservation, serial: Serial) {
        reservation.submitted = true;
        for &index in reservation.chunks.iter().flatten() {
            if let Some(chunk) = &mut self.chunks[index] {
                chunk.serial = serial;
            }
        }
    }

    /// Ends a reservation (the list was cleared or dropped). Its chunks become reusable once
    /// their serial completes; a list never submitted leaves them free at once.
    pub fn release(&mut self, reservation: Reservation) {
        for &index in reservation.chunks.iter().flatten() {
            if let Some(chunk) = &mut self.chunks[index] {
                chunk.reserved = false;
            }
        }
        self.reservations -= 1;
    }

    /// The buffer behind `size` bytes at `offset` of a list's `chunk` in `ring`; panics when
    /// the list names memory it never reserved.
    pub fn get(
        &self,
        reservation: &Reservation,
        ring: usize,
        chunk: u32,
        offset: u32,
        size: u64,
    ) -> &Buffer {
        let index = *reservation.chunks[ring]
            .get(chunk as usize)
            .expect("Metal list references an unknown ring chunk");
        let chunk = self.chunks[index]
            .as_ref()
            .expect("reserved Metal chunk was freed");
        assert!(
            crate::device::fits(u64::from(chunk.used), u64::from(offset), size),
            "Metal list references unreserved ring bytes"
        );
        &chunk.buffer
    }

    /// Frees idle chunks above the idle budget.
    pub fn trim(&mut self, done: Serial) {
        let mut capacity = 0usize;
        let mut freed = Vec::new();
        for (index, entry) in self.chunks.iter_mut().enumerate() {
            let Some(chunk) = entry else { continue };
            if chunk.reserved || chunk.serial > done {
                continue;
            }
            if chunk.buffer.len() <= IDLE_BUDGET - capacity {
                capacity += chunk.buffer.len();
            } else {
                self.allocated -= chunk.buffer.len();
                *entry = None;
                freed.push(index);
            }
        }
        for current in &mut self.current {
            if current.is_some_and(|index| freed.contains(&index)) {
                *current = None;
            }
        }
    }

    /// Lists still holding reservations.
    pub fn live_reservations(&self) -> usize {
        self.reservations
    }
}
