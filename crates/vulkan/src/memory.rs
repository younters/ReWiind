//! Device-memory blocks and sub-allocation. Port of `zig/vulkan/memory.zig`.
//!
//! Images and buffers use separate blocks so two allocations never share a
//! `bufferImageGranularity` page. Free ranges coalesce. A dedicated allocation is used when the
//! driver requires one. Buffer blocks are mapped once for their lifetime.

use ash::vk;

use crate::device::Device;
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Optimal-tiling images in device-local memory.
    Image,
    /// Host-visible buffers the CPU writes and the GPU reads (rings, uploads, parameters).
    Write,
    /// Host-visible buffers the GPU writes and the CPU reads (read slots); host-cached if possible.
    Read,
}

#[derive(Clone, Copy, Debug)]
struct Range {
    start: u64,
    end: u64,
}

struct Block {
    handle: vk::DeviceMemory,
    mapped: *mut u8,
    size: u64,
    /// `nonCoherentAtomSize` for non-coherent host memory, else 0.
    atom: u64,
    memory_type: u32,
    /// Host-cached memory: CPU reads run at cache speed rather than uncached-load speed.
    cached: bool,
    class: Class,
    dedicated: bool,
    free: Vec<Range>,
    live: usize,
}

impl Block {
    fn take(&mut self, size: u64, alignment: u64) -> Option<u64> {
        for i in 0..self.free.len() {
            let range = self.free[i];
            let Some(padded) = range.start.checked_add(alignment - 1) else {
                continue;
            };
            let offset = padded & !(alignment - 1);
            if offset > range.end || size > range.end - offset {
                continue;
            }
            let end = offset + size;
            if offset == range.start {
                if end == range.end {
                    self.free.remove(i);
                } else {
                    self.free[i].start = end;
                }
            } else {
                self.free[i].end = offset;
                if end != range.end {
                    self.free.insert(
                        i + 1,
                        Range {
                            start: end,
                            end: range.end,
                        },
                    );
                }
            }
            self.live += 1;
            return Some(offset);
        }
        None
    }

    fn put(&mut self, range: Range) {
        let index = self
            .free
            .iter()
            .position(|r| r.start >= range.start)
            .unwrap_or(self.free.len());
        let joins_left = index != 0 && self.free[index - 1].end == range.start;
        let joins_right = index < self.free.len() && self.free[index].start == range.end;
        match (joins_left, joins_right) {
            (true, true) => {
                let right = self.free.remove(index);
                self.free[index - 1].end = right.end;
            }
            (true, false) => self.free[index - 1].end = range.end,
            (false, true) => self.free[index].start = range.start,
            (false, false) => self.free.insert(index, range),
        }
    }
}

/// A range of a block. Copy it freely; release it exactly once.
#[derive(Clone, Copy, Debug)]
pub struct Allocation {
    block: usize,
    pub memory: vk::DeviceMemory,
    pub offset: u64,
    pub size: u64,
    block_size: u64,
    atom: u64,
    /// The mapped address of `offset`, or null for image memory.
    mapped: *mut u8,
    /// The memory is host-cached (see [`Block::cached`]).
    pub cached: bool,
}

// SAFETY: the mapped pointer stays valid until the allocation is released; access to the bytes
// is synchronized by the owner of the allocation (one thread writes a buffer at a time).
unsafe impl Send for Allocation {}
// SAFETY: as above.
unsafe impl Sync for Allocation {}

impl Allocation {
    pub fn mapped(&self) -> *mut u8 {
        assert!(
            !self.mapped.is_null(),
            "Vulkan memory: image allocations cannot be mapped"
        );
        self.mapped
    }

    fn mapped_range(&self, offset: u64, size: u64) -> Option<vk::MappedMemoryRange<'static>> {
        if self.atom == 0 || size == 0 {
            return None;
        }
        let start = (self.offset + offset) / self.atom * self.atom;
        let end = self.offset + offset + size;
        let aligned_end = end
            .checked_add(self.atom - 1)
            .map_or(self.block_size, |p| p & !(self.atom - 1));
        Some(
            vk::MappedMemoryRange::default()
                .memory(self.memory)
                .offset(start)
                .size(aligned_end.min(self.block_size) - start),
        )
    }

    /// Makes host writes in `offset..offset + size` visible to the device (non-coherent memory).
    pub fn flush(&self, device: &Device, offset: u64, size: u64) -> Result<()> {
        let Some(range) = self.mapped_range(offset, size) else {
            return Ok(());
        };
        // SAFETY: the range lies in a mapped block of this device, rounded to the atom size.
        device.check(unsafe { device.raw().flush_mapped_memory_ranges(&[range]) })
    }

    /// Makes device writes in `offset..offset + size` visible to the host (non-coherent memory).
    pub fn invalidate(&self, device: &Device, offset: u64, size: u64) -> Result<()> {
        let Some(range) = self.mapped_range(offset, size) else {
            return Ok(());
        };
        // SAFETY: as in `flush`.
        device.check(unsafe { device.raw().invalidate_mapped_memory_ranges(&[range]) })
    }
}

/// See [`Allocator::usage`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryUsage {
    pub blocks: usize,
    pub bytes: u64,
    pub allocations: usize,
}

#[derive(Default)]
pub struct Allocator {
    blocks: Vec<Option<Block>>,
}

// SAFETY: blocks hold mapped pointers only; the allocator is used behind the device's mutex.
unsafe impl Send for Allocator {}

fn find_type(
    properties: &vk::PhysicalDeviceMemoryProperties,
    mask: u32,
    flags: vk::MemoryPropertyFlags,
) -> Option<u32> {
    properties
        .memory_types_as_slice()
        .iter()
        .enumerate()
        .find(|(i, t)| mask & (1 << i) != 0 && t.property_flags.contains(flags))
        .map(|(i, _)| i as u32)
}

/// Which types exist is queried, never assumed: the Pi 5 may offer one coherent, uncached
/// type. Write rings prefer device-local host-visible memory (unified memory), read slots
/// prefer host-cached memory (architecture doc, "Memory").
fn choose_type(
    properties: &vk::PhysicalDeviceMemoryProperties,
    mask: u32,
    class: Class,
) -> Option<u32> {
    use vk::MemoryPropertyFlags as F;
    let preferences: Vec<F> = match class {
        Class::Image => vec![F::DEVICE_LOCAL],
        Class::Write => vec![
            F::DEVICE_LOCAL | F::HOST_VISIBLE | F::HOST_COHERENT,
            F::HOST_VISIBLE | F::HOST_COHERENT,
            F::HOST_VISIBLE,
        ],
        Class::Read => vec![
            F::HOST_VISIBLE | F::HOST_CACHED | F::HOST_COHERENT,
            F::HOST_VISIBLE | F::HOST_CACHED,
            F::HOST_VISIBLE | F::HOST_COHERENT,
            F::HOST_VISIBLE,
        ],
    };
    preferences
        .iter()
        .find_map(|&flags| find_type(properties, mask, flags))
}

#[derive(Clone, Copy)]
pub enum Dedicated {
    No,
    Buffer(vk::Buffer),
    Image(vk::Image),
}

impl Allocator {
    pub fn allocate(
        &mut self,
        device: &Device,
        requirements: vk::MemoryRequirements,
        class: Class,
        dedicated: Dedicated,
    ) -> Result<Allocation> {
        let properties = device.memory_properties();
        let memory_type = choose_type(properties, requirements.memory_type_bits, class)
            .ok_or(Error::Unsupported("a matching memory type"))?;
        let flags = properties.memory_types[memory_type as usize].property_flags;
        let atom =
            if class != Class::Image && !flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT) {
                device.limits().non_coherent_atom_size
            } else {
                0
            };
        let alignment = requirements.alignment.max(atom).max(1);
        let is_dedicated = !matches!(dedicated, Dedicated::No);
        let size = if is_dedicated || atom == 0 {
            requirements.size
        } else {
            requirements
                .size
                .checked_add(atom - 1)
                .ok_or(Error::OutOfMemory)?
                & !(atom - 1)
        };
        if is_dedicated {
            let index = self.add_block(device, size, memory_type, class, atom, dedicated)?;
            let block = self.blocks[index].as_mut().expect("block just added");
            block.live = 1;
            return Ok(self.allocation(index, 0, size));
        }
        for index in 0..self.blocks.len() {
            let Some(block) = self.blocks[index].as_mut() else {
                continue;
            };
            if block.dedicated || block.class != class || block.memory_type != memory_type {
                continue;
            }
            if let Some(offset) = block.take(size, alignment) {
                return Ok(self.allocation(index, offset, size));
            }
        }
        let heap = properties.memory_heaps
            [properties.memory_types[memory_type as usize].heap_index as usize]
            .size;
        let preferred: u64 = if class == Class::Image {
            32 << 20
        } else {
            16 << 20
        };
        let block_size = size.max(preferred.min(heap / 8));
        let index =
            match self.add_block(device, block_size, memory_type, class, atom, Dedicated::No) {
                Ok(index) => index,
                Err(Error::OutOfMemory) if block_size != size => {
                    self.add_block(device, size, memory_type, class, atom, Dedicated::No)?
                }
                Err(error) => return Err(error),
            };
        let offset = self.blocks[index]
            .as_mut()
            .and_then(|b| b.take(size, alignment))
            .expect("a new block holds its first allocation");
        Ok(self.allocation(index, offset, size))
    }

    fn allocation(&self, index: usize, offset: u64, size: u64) -> Allocation {
        let block = self.blocks[index].as_ref().expect("live block");
        Allocation {
            block: index,
            memory: block.handle,
            offset,
            size,
            block_size: block.size,
            atom: block.atom,
            cached: block.cached,
            mapped: if block.mapped.is_null() {
                block.mapped
            } else {
                // SAFETY: `offset` lies inside the mapped block.
                unsafe { block.mapped.add(offset as usize) }
            },
        }
    }

    fn add_block(
        &mut self,
        device: &Device,
        size: u64,
        memory_type: u32,
        class: Class,
        atom: u64,
        dedicated: Dedicated,
    ) -> Result<usize> {
        let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::default();
        let is_dedicated = match dedicated {
            Dedicated::No => false,
            Dedicated::Buffer(buffer) => {
                dedicated_info = dedicated_info.buffer(buffer);
                true
            }
            Dedicated::Image(image) => {
                dedicated_info = dedicated_info.image(image);
                true
            }
        };
        let mut info = vk::MemoryAllocateInfo::default()
            .allocation_size(size)
            .memory_type_index(memory_type);
        if is_dedicated {
            info = info.push_next(&mut dedicated_info);
        }
        // SAFETY: the type index comes from this device's memory properties.
        let handle = device.check(unsafe { device.raw().allocate_memory(&info, None) })?;
        let mut mapped = std::ptr::null_mut();
        if class != Class::Image {
            // SAFETY: host-visible memory just allocated, mapped once for its whole lifetime.
            let pointer = unsafe {
                device
                    .raw()
                    .map_memory(handle, 0, size, vk::MemoryMapFlags::empty())
            };
            match device.check(pointer) {
                Ok(pointer) => mapped = pointer.cast(),
                Err(error) => {
                    // SAFETY: nothing is bound to the memory yet.
                    unsafe { device.raw().free_memory(handle, None) };
                    return Err(error);
                }
            }
        }
        let cached = device.memory_properties().memory_types[memory_type as usize]
            .property_flags
            .contains(vk::MemoryPropertyFlags::HOST_CACHED);
        let block = Block {
            handle,
            mapped,
            size,
            atom,
            memory_type,
            cached,
            class,
            dedicated: is_dedicated,
            free: if is_dedicated {
                Vec::new()
            } else {
                vec![Range {
                    start: 0,
                    end: size,
                }]
            },
            live: 0,
        };
        if let Some(index) = self.blocks.iter().position(Option::is_none) {
            self.blocks[index] = Some(block);
            Ok(index)
        } else {
            self.blocks.push(Some(block));
            Ok(self.blocks.len() - 1)
        }
    }

    /// Returns `allocation` to its block. The resource bound to it must already be destroyed.
    pub fn release(&mut self, device: &Device, allocation: Allocation) {
        let block = self.blocks[allocation.block]
            .as_mut()
            .expect("Vulkan memory: release of a freed block");
        assert!(
            block.live != 0,
            "Vulkan memory: released a block with no live allocations"
        );
        if !block.dedicated {
            block.put(Range {
                start: allocation.offset,
                end: allocation.offset + allocation.size,
            });
        }
        block.live -= 1;
        if block.live != 0 {
            return;
        }
        if !block.dedicated {
            // Keep one empty block per pool for future resources.
            let (memory_type, class) = (block.memory_type, block.class);
            let other_empty = self.blocks.iter().enumerate().any(|(i, other)| {
                i != allocation.block
                    && other.as_ref().is_some_and(|o| {
                        !o.dedicated
                            && o.live == 0
                            && o.memory_type == memory_type
                            && o.class == class
                    })
            });
            if !other_empty {
                return;
            }
        }
        let block = self.blocks[allocation.block].take().expect("live block");
        destroy(device.raw(), &block);
    }

    /// Gives the blocks kept for future resources back to the driver.
    pub(crate) fn trim(&mut self, device: &Device) {
        for slot in &mut self.blocks {
            if let Some(block) = slot.take_if(|block| block.live == 0) {
                destroy(device.raw(), &block);
            }
        }
    }

    /// Device memory held now: blocks, their bytes and the live allocations in them.
    pub fn usage(&self) -> MemoryUsage {
        let mut usage = MemoryUsage::default();
        for block in self.blocks.iter().flatten() {
            usage.blocks += 1;
            usage.bytes += block.size;
            usage.allocations += block.live;
        }
        usage
    }

    pub(crate) fn shutdown(&mut self, device: &ash::Device) {
        for block in self.blocks.drain(..).flatten() {
            if block.live != 0 {
                eprintln!(
                    "Vulkan memory: {} allocations remain live at shutdown",
                    block.live
                );
            }
            destroy(device, &block);
        }
    }
}

fn destroy(device: &ash::Device, block: &Block) {
    // SAFETY: no resource is bound to the block any more (or the device is shutting down idle).
    unsafe {
        if !block.mapped.is_null() {
            device.unmap_memory(block.handle);
        }
        device.free_memory(block.handle, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block() -> Block {
        Block {
            handle: vk::DeviceMemory::null(),
            mapped: std::ptr::null_mut(),
            size: 1024,
            atom: 0,
            memory_type: 0,
            cached: false,
            class: Class::Write,
            dedicated: false,
            free: vec![Range {
                start: 0,
                end: 1024,
            }],
            live: 0,
        }
    }

    #[test]
    fn free_ranges_split_and_coalesce() {
        let mut b = block();
        let a = b.take(100, 1).expect("fits");
        let c = b.take(100, 256).expect("fits");
        assert_eq!((a, c), (0, 256));
        b.put(Range {
            start: a,
            end: a + 100,
        });
        b.put(Range {
            start: c,
            end: c + 100,
        });
        assert_eq!(b.free.len(), 1);
        assert_eq!((b.free[0].start, b.free[0].end), (0, 1024));
    }
}
