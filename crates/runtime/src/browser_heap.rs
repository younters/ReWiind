//! Untouched zero pages for the machine's large boot buffers in the web build (spec 05d).
//!
//! The wasm allocator clears every zeroed allocation it carves from its heap, so a buffer that
//! the run never writes still costs its whole size in the browser. Linear memory that
//! `memory.grow` adds is zero and costs nothing until written. Inside an [`untouched`] scope,
//! the machine entry's allocator serves large zeroed allocations from such fresh pages.
//! These buffers live as long as the machine. One that is freed keeps its pages: the next
//! fresh request that fits reuses them after clearing them.
//!
//! The scope is a no-op in every other build, and outside the scope the allocator only
//! forwards to the default one.

#[cfg(target_arch = "wasm32")]
pub use wasm::{Allocator, untouched};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Untouched;

/// While the returned guard lives, large zeroed allocations take fresh pages (web build only).
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub(crate) fn untouched() -> Untouched {
    Untouched
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::UnsafeCell;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    const PAGE: usize = 65536;
    /// Smaller zeroed allocations stay with the default allocator.
    const MIN_BYTES: usize = 1 << 20;
    const SLOTS: usize = 16;

    #[derive(Clone, Copy)]
    struct Region {
        start: usize,
        bytes: usize,
        free: bool,
    }

    struct Regions {
        list: UnsafeCell<[Region; SLOTS]>,
        count: UnsafeCell<usize>,
    }

    // SAFETY: The machine owns an unshared Wasm memory and has no other threads.
    unsafe impl Sync for Regions {}

    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static REGIONS: Regions = Regions {
        list: UnsafeCell::new(
            [Region {
                start: 0,
                bytes: 0,
                free: false,
            }; SLOTS],
        ),
        count: UnsafeCell::new(0),
    };

    pub struct Untouched(bool);

    /// While the returned guard lives, zeroed allocations of 1 MiB or more take fresh pages.
    pub fn untouched() -> Untouched {
        Untouched(ACTIVE.swap(true, Relaxed))
    }

    impl Drop for Untouched {
        fn drop(&mut self) {
            ACTIVE.store(self.0, Relaxed);
        }
    }

    fn regions() -> &'static mut [Region] {
        // SAFETY: No reference to the table outlives the allocator operation or crosses a
        // reentrant call.
        unsafe { &mut (&mut *REGIONS.list.get())[..*REGIONS.count.get()] }
    }

    fn find(ptr: *mut u8) -> Option<&'static mut Region> {
        let address = ptr as usize;
        regions()
            .iter_mut()
            .find(|region| address >= region.start && address < region.start + region.bytes)
    }

    unsafe fn fresh(layout: Layout) -> *mut u8 {
        let bytes = layout.size().div_ceil(PAGE) * PAGE;
        if let Some(region) = regions()
            .iter_mut()
            .find(|region| region.free && region.bytes >= bytes)
        {
            region.free = false;
            let start = region.start as *mut u8;
            // SAFETY: This free region covers the layout and was reserved above.
            unsafe { start.write_bytes(0, layout.size()) };
            return start;
        }
        // SAFETY: The slice borrow ended and this single-threaded update cannot reenter.
        let count = unsafe { &mut *REGIONS.count.get() };
        if *count == SLOTS {
            // SAFETY: The caller provided a valid nonempty allocation layout.
            return unsafe { System.alloc_zeroed(layout) };
        }
        let previous = core::arch::wasm32::memory_grow(0, bytes / PAGE);
        if previous == usize::MAX {
            return std::ptr::null_mut();
        }
        let start = previous * PAGE;
        // SAFETY: The slot check left room for this entry. The list is separate from the borrowed
        // count.
        unsafe {
            (*REGIONS.list.get())[*count] = Region {
                start,
                bytes,
                free: false,
            };
        }
        *count += 1;
        start as *mut u8
    }

    /// The machine entry's allocator: the default one, plus fresh pages inside [`untouched`].
    pub struct Allocator;

    // SAFETY: Unshared linear memory supplies disjoint, page-aligned zeroed spans. The table
    // tracks them through realloc and dealloc. All other blocks belong to System.
    unsafe impl GlobalAlloc for Allocator {
        #[inline]
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: Forward the original valid allocation layout unchanged.
            unsafe { System.alloc(layout) }
        }

        #[inline]
        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            if layout.size() >= MIN_BYTES && layout.align() <= PAGE && ACTIVE.load(Relaxed) {
                // SAFETY: The requested alignment fits a page and the size is nonzero.
                return unsafe { fresh(layout) };
            }
            // SAFETY: Forward the original valid zeroed allocation layout unchanged.
            unsafe { System.alloc_zeroed(layout) }
        }

        #[inline]
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            if layout.size() >= MIN_BYTES
                && let Some(region) = find(ptr)
            {
                region.free = true;
                return;
            }
            // SAFETY: Only System blocks can reach here. Region blocks retain a size at least
            // MIN_BYTES.
            unsafe { System.dealloc(ptr, layout) }
        }

        #[inline]
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            if layout.size() >= MIN_BYTES
                && let Some(region) = find(ptr)
            {
                // Every later call names this block with a size of at least MIN_BYTES, which
                // is what lets `dealloc` skip the region search for smaller blocks.
                if (MIN_BYTES..=region.bytes).contains(&new_size) {
                    return ptr;
                }
                // SAFETY: GlobalAlloc::realloc requires a valid new size at the original
                // alignment.
                let new = unsafe {
                    System.alloc(Layout::from_size_align_unchecked(new_size, layout.align()))
                };
                if !new.is_null() {
                    // SAFETY: The live region and new System block are disjoint. Both cover the
                    // smaller size.
                    unsafe { new.copy_from_nonoverlapping(ptr, layout.size().min(new_size)) };
                    region.free = true;
                }
                return new;
            }
            // SAFETY: This is a System allocation with its original layout and a valid new size.
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }
}
