//! Executable W^X code buffer and per-architecture instruction-cache maintenance.
//!
//! Linux flips page protections with `mprotect` around each write. macOS maps chunks with
//! `MAP_JIT` and flips the calling thread's view with `pthread_jit_write_protect_np`, which
//! keeps the pages W^X for that thread without changing the mapping; the JIT is single-threaded.
//!
//! Allocations query `sysconf(_SC_PAGESIZE)` so 16 KiB pages (such as Raspberry Pi 5 Linux)
//! and 4 KiB pages are both handled without assumptions. Emitted code is accepted as raw bytes
//! aligned to `CODE_ALIGN`, so fixed-width (aarch64) and variable-width (x86-64) backends share
//! the same allocator.

use std::ffi::c_void;
use std::ptr::NonNull;

#[cfg(target_os = "linux")]
const PROT_NONE: i32 = 0;
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const PROT_EXEC: i32 = 4;
const MAP_PRIVATE: i32 = 0x02;
#[cfg(target_os = "linux")]
const MAP_ANONYMOUS: i32 = 0x20;
#[cfg(target_os = "macos")]
const MAP_ANONYMOUS: i32 = 0x1000;
#[cfg(target_os = "linux")]
const MAP_NORESERVE: i32 = 0x4000;
#[cfg(target_os = "macos")]
const MAP_JIT: i32 = 0x800;
const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;
#[cfg(target_os = "linux")]
const SC_PAGESIZE: i32 = 30;
#[cfg(target_os = "macos")]
const SC_PAGESIZE: i32 = 29;

const CODE_ALIGN: usize = 16;
const DEFAULT_CHUNK_BYTES: usize = 2 * 1024 * 1024;
/// A title that rewrites its own code leaves retired blocks behind; a full buffer drops every
/// block and warm-up count, so it must be rare. Ocarina of Time (Virtual Console) fills about
/// 110 MB in 25 seconds and 190 MB in two minutes. Memory is used only as chunks fill. The
/// chunks lie side by side in one range of addresses, as a direct branch reaches 128 MiB; a
/// block farther than that from another reaches it through the dispatcher.
const MAX_CHUNKS: usize = 128;

unsafe extern "C" {
    /// Linux `mmap(2)`.
    ///
    /// # Safety
    /// Caller must pass valid flags and length, and check for `MAP_FAILED`.
    fn mmap(
        addr: *mut c_void,
        length: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: isize,
    ) -> *mut c_void;

    /// Linux `mprotect(2)`.
    ///
    /// # Safety
    /// `addr` must be page-aligned and `[addr, addr + len)` must belong to valid mappings
    /// owned by this allocator with no concurrent execution in the range when removing `PROT_EXEC`.
    #[cfg(target_os = "linux")]
    fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;

    /// Linux `munmap(2)`.
    ///
    /// # Safety
    /// `[addr, addr + length)` must be an active mapping owned exclusively by the caller with
    /// no live references or executing code inside it.
    fn munmap(addr: *mut c_void, length: usize) -> i32;

    /// POSIX `sysconf(3)`.
    ///
    /// # Safety
    /// `name` must be a valid `_SC_*` constant for the host OS.
    fn sysconf(name: i32) -> isize;
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    /// macOS: make `MAP_JIT` pages writable (0) or executable (non-zero) for this thread.
    fn pthread_jit_write_protect_np(enabled: i32);

    /// macOS: make the instruction cache coherent with data written at `[start, start + len)`.
    fn sys_icache_invalidate(start: *mut c_void, len: usize);
}

/// Open `[page, page + len)` (page-aligned, inside a chunk) for writing by this thread.
///
/// # Safety
/// The range must lie inside a chunk's mapping and no JIT code may be executing.
#[cfg(target_os = "linux")]
unsafe fn open_for_write(page: *mut u8, len: usize) -> i32 {
    // SAFETY: Guaranteed by the caller.
    unsafe { mprotect(page.cast::<c_void>(), len, PROT_READ | PROT_WRITE) }
}

#[cfg(target_os = "macos")]
unsafe fn open_for_write(_page: *mut u8, _len: usize) -> i32 {
    // SAFETY: Only changes this thread's view of `MAP_JIT` pages.
    unsafe { pthread_jit_write_protect_np(0) };
    0
}

/// Make `[page, page + len)` executable again after writing `[dst, dst + written)` in it.
///
/// # Safety
/// As for `open_for_write`, with the same range.
#[cfg(target_os = "linux")]
unsafe fn close_for_exec(page: *mut u8, len: usize, dst: *mut u8, written: usize) -> i32 {
    // SAFETY: Guaranteed by the caller; the range is still RW, so it is readable.
    unsafe {
        flush_icache(dst, written);
        mprotect(page.cast::<c_void>(), len, PROT_READ | PROT_EXEC)
    }
}

#[cfg(target_os = "macos")]
unsafe fn close_for_exec(_page: *mut u8, _len: usize, dst: *mut u8, written: usize) -> i32 {
    // SAFETY: Guaranteed by the caller.
    unsafe {
        pthread_jit_write_protect_np(1);
        sys_icache_invalidate(dst.cast::<c_void>(), written);
    }
    0
}

/// Failure modes for allocating or publishing executable machine code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferError {
    /// The code buffer reached its configured byte cap and should be reset.
    Full,
    /// An OS virtual-memory call (`mmap` or initial `mprotect`) failed before modifying live pages.
    OsError,
    /// `mprotect` failed while transitioning pages that may hold previously published code,
    /// potentially leaving `[page_start, page_end)` non-executable.
    ProtectFailed { page_start: usize, page_end: usize },
}

/// Pages this allocator mapped.
struct Mapping {
    ptr: NonNull<u8>,
    len: usize,
}

impl Mapping {
    /// Map `len` bytes anywhere: on Linux with `prot` and `extra` flags, on macOS always as
    /// `MAP_JIT`, whose pages a thread can either write or execute (`open_for_write`).
    fn new(len: usize, prot: i32, extra: i32) -> Result<Self, BufferError> {
        #[cfg(target_os = "macos")]
        let (prot, extra) = (prot | PROT_READ | PROT_WRITE | PROT_EXEC, extra | MAP_JIT);
        let flags = MAP_PRIVATE | MAP_ANONYMOUS | extra;
        // SAFETY: An anonymous private mapping at an address the system chooses. The result is
        // checked against `MAP_FAILED` and null.
        let raw = unsafe { mmap(std::ptr::null_mut(), len, prot, flags, -1, 0) };
        if raw == MAP_FAILED {
            return Err(BufferError::OsError);
        }
        let ptr = NonNull::new(raw.cast::<u8>()).ok_or(BufferError::OsError)?;
        Ok(Self { ptr, len })
    }

    /// Reserve `len` bytes of addresses, which take no memory until they are written.
    fn reserve(len: usize) -> Result<Self, BufferError> {
        #[cfg(target_os = "linux")]
        return Self::new(len, PROT_NONE, MAP_NORESERVE);
        #[cfg(target_os = "macos")]
        Self::new(len, 0, 0)
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `Mapping::new` mapped exactly this range, and `CodeBuffer` owns it
        // exclusively with no code executing in it during drop.
        unsafe {
            let _ = munmap(self.ptr.as_ptr().cast::<c_void>(), self.len);
        }
    }
}

struct Chunk {
    ptr: NonNull<u8>,
    len: usize,
    used: usize,
    /// The chunk's own pages, if it does not lie in `CodeBuffer::range`.
    _own: Option<Mapping>,
}

/// Strictly W^X bump allocator for native machine code bytes.
pub(crate) struct CodeBuffer {
    page_size: usize,
    chunk_bytes: usize,
    chunks: Vec<Chunk>,
    /// Keep the chunks in one range.
    one_range: bool,
    /// Room for `MAX_CHUNKS` chunks, filled in order. None before the first chunk, and while
    /// the chunks have mappings of their own because the system refused the range.
    range: Option<Mapping>,
    #[cfg(test)]
    pub(crate) fail_reservation: bool,
    #[cfg(test)]
    fail_next_rx_mprotect: bool,
    /// Tests: emit at most this many bytes in all before reporting the buffer full.
    #[cfg(test)]
    limit: Option<usize>,
}

impl CodeBuffer {
    /// A buffer whose blocks branch to each other.
    pub(crate) fn in_one_range() -> Self {
        Self {
            one_range: true,
            ..Self::new()
        }
    }

    /// A buffer for a little code that is reached by address.
    pub(crate) fn new() -> Self {
        let page_size = host_page_size();
        let chunk_bytes = align_up(DEFAULT_CHUNK_BYTES, page_size);
        Self {
            page_size,
            chunk_bytes,
            chunks: Vec::new(),
            one_range: false,
            range: None,
            #[cfg(test)]
            fail_reservation: false,
            #[cfg(test)]
            fail_next_rx_mprotect: false,
            #[cfg(test)]
            limit: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn page_size(&self) -> usize {
        self.page_size
    }

    #[cfg(test)]
    pub(crate) fn fail_next_rx_mprotect(&mut self) {
        self.fail_next_rx_mprotect = true;
    }

    /// Bytes emitted since the last reset, with alignment.
    #[cfg(test)]
    pub(crate) fn used(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.used).sum()
    }

    /// The chunks mapped.
    #[cfg(test)]
    pub(crate) fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Report the buffer full once `limit` bytes would be in use.
    #[cfg(test)]
    pub(crate) fn set_limit(&mut self, limit: usize) {
        self.limit = Some(limit);
    }

    #[inline]
    fn take_fail_rx(&mut self) -> bool {
        #[cfg(test)]
        {
            std::mem::take(&mut self.fail_next_rx_mprotect)
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    /// Copy `bytes` into executable memory using RW -> write -> icache flush -> RX,
    /// returning the aligned entry address of the written machine code.
    pub(crate) fn emit(&mut self, bytes: &[u8]) -> Result<*const u8, BufferError> {
        let byte_len = bytes.len();
        if byte_len == 0 || byte_len > self.chunk_bytes {
            return Err(BufferError::Full);
        }
        #[cfg(test)]
        if self
            .limit
            .is_some_and(|limit| align_up(self.used(), CODE_ALIGN) + byte_len > limit)
        {
            return Err(BufferError::Full);
        }

        let need_chunk = self.chunks.last().is_none_or(|chunk| {
            let offset = align_up(chunk.used, CODE_ALIGN);
            offset
                .checked_add(byte_len)
                .is_none_or(|end| end > chunk.len)
        });
        if need_chunk {
            if self.chunks.len() >= MAX_CHUNKS {
                return Err(BufferError::Full);
            }
            let chunk = self.alloc_chunk()?;
            self.chunks.push(chunk);
        }

        let fail_rx = self.take_fail_rx();
        let page_size = self.page_size;
        let chunk = self
            .chunks
            .last_mut()
            .expect("chunk list is non-empty after allocation");
        let had_published = chunk.used != 0;
        let offset = align_up(chunk.used, CODE_ALIGN);
        let base_addr = chunk.ptr.as_ptr().addr();
        let dst_addr = base_addr + offset;
        let page_start = dst_addr & !(page_size - 1);
        let page_end = align_up(dst_addr + byte_len, page_size);
        let protect_len = page_end - page_start;
        let page_ptr = chunk.ptr.as_ptr().with_addr(page_start);

        // SAFETY: `page_ptr` is page-aligned and `[page_start, page_end)` lies strictly within
        // `chunk`'s `mmap` allocation. The JIT is single-threaded and no JIT block is currently
        // executing on the call stack when `emit` runs.
        let rw = unsafe { open_for_write(page_ptr, protect_len) };
        if rw != 0 {
            return Err(if had_published {
                BufferError::ProtectFailed {
                    page_start,
                    page_end,
                }
            } else {
                BufferError::OsError
            });
        }

        let dst = chunk.ptr.as_ptr().with_addr(dst_addr);
        // SAFETY: `[dst, dst + byte_len)` is within the freshly RW-protected range of `chunk`,
        // aligned to `CODE_ALIGN`, and non-overlapping with `bytes`.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, byte_len);
        }

        // SAFETY: `[page_start, page_end)` is the same page-aligned range inside `chunk`;
        // making it executable restores W^X before returning the executable pointer.
        let rx = unsafe { close_for_exec(page_ptr, protect_len, dst, byte_len) };
        let rx = if fail_rx { -1 } else { rx };
        if rx != 0 {
            return Err(BufferError::ProtectFailed {
                page_start,
                page_end,
            });
        }

        chunk.used = offset + byte_len;
        Ok(dst.cast_const())
    }

    /// Patch `bytes` in place at an address previously emitted into this buffer using
    /// RW -> write -> icache flush -> RX.
    pub(crate) fn patch_bytes(&mut self, dst_addr: usize, bytes: &[u8]) -> Result<(), BufferError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let fail_rx = self.take_fail_rx();
        let page_size = self.page_size;
        let Some(end_addr) = dst_addr.checked_add(bytes.len()) else {
            return Err(BufferError::OsError);
        };
        let chunk = self
            .chunks
            .iter()
            .find(|chunk| {
                let base = chunk.ptr.as_ptr().addr();
                dst_addr >= base && end_addr <= base + chunk.used
            })
            .ok_or(BufferError::OsError)?;
        let page_start = dst_addr & !(page_size - 1);
        let page_end = align_up(end_addr, page_size);
        let protect_len = page_end - page_start;
        let page_ptr = chunk.ptr.as_ptr().with_addr(page_start);

        // SAFETY: `page_ptr` is page-aligned and `[page_start, page_end)` lies strictly within
        // `chunk`'s active `mmap` allocation. No JIT code is executing on the call stack.
        let rw = unsafe { open_for_write(page_ptr, protect_len) };
        if rw != 0 {
            return Err(BufferError::ProtectFailed {
                page_start,
                page_end,
            });
        }

        let dst = chunk.ptr.as_ptr().with_addr(dst_addr);
        // SAFETY: `[dst, dst + bytes.len())` is within the freshly RW-protected range of `chunk`
        // and non-overlapping with `bytes`.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        }

        // SAFETY: Restores W^X (RX) on the same page-aligned range inside `chunk`.
        let rx = unsafe { close_for_exec(page_ptr, protect_len, dst, bytes.len()) };
        let rx = if fail_rx { -1 } else { rx };
        if rx != 0 {
            return Err(BufferError::ProtectFailed {
                page_start,
                page_end,
            });
        }
        Ok(())
    }

    /// Reclaim all emitted code space while keeping the first RX chunk mapped for reuse.
    /// Caller must drop all pointers into the buffer first.
    pub(crate) fn reset(&mut self) {
        if self.range.is_some() && self.chunks.len() > 1 {
            // Only unmapping gives memory back on macOS, and a `MAP_JIT` range cannot be filled
            // in again.
            self.discard_all();
        }
        self.chunks.truncate(1);
        if let Some(chunk) = self.chunks.first_mut() {
            chunk.used = 0;
        }
    }

    /// Unmap and drop every chunk (used to recover after a failed `mprotect` transition so no
    /// page remains RW or partially protected). Caller must drop all cached pointers first.
    pub(crate) fn discard_all(&mut self) {
        self.chunks.clear();
        self.range = None;
    }

    fn alloc_chunk(&mut self) -> Result<Chunk, BufferError> {
        let len = self.chunk_bytes;
        if self.one_range && self.chunks.is_empty() && self.range.is_none() {
            self.range = self.reserve_range();
        }
        let (ptr, own) = if let Some(range) = &self.range {
            let offset = self.chunks.len() * len;
            assert!(offset + len <= range.len);
            // SAFETY: Inside the range, as just checked.
            (unsafe { range.ptr.add(offset) }, None)
        } else {
            let own = Mapping::new(len, PROT_READ | PROT_WRITE, 0)?;
            (own.ptr, Some(own))
        };
        // Linux: no page stays writable outside `emit`. macOS: a `MAP_JIT` chunk is writable or
        // executable per thread, never both (`open_for_write`), and starts executable.
        #[cfg(target_os = "linux")]
        // SAFETY: These pages are the new chunk's, which holds no code yet.
        if unsafe { mprotect(ptr.as_ptr().cast::<c_void>(), len, PROT_READ | PROT_EXEC) } != 0 {
            return Err(BufferError::OsError);
        }
        Ok(Chunk {
            ptr,
            len,
            used: 0,
            _own: own,
        })
    }

    fn reserve_range(&self) -> Option<Mapping> {
        #[cfg(test)]
        if self.fail_reservation {
            return None;
        }
        Mapping::reserve(self.chunk_bytes * MAX_CHUNKS).ok()
    }
}

fn host_page_size() -> usize {
    // SAFETY: `SC_PAGESIZE` is a valid `sysconf` query for the host OS with no memory side effects.
    let size = unsafe { sysconf(SC_PAGESIZE) };
    if size > 0 && (size as usize).is_power_of_two() {
        size as usize
    } else {
        16384
    }
}

#[inline]
fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

/// Per-architecture instruction-cache synchronization hook.
///
/// On aarch64, cleans the data cache and invalidates the instruction cache to the Point of
/// Unification. On architectures with coherent instruction caches (such as x86-64), this is a
/// no-op.
///
/// # Safety
/// `[ptr, ptr + len)` must be readable mapped memory owned by the caller.
#[cfg(target_os = "linux")]
unsafe fn flush_icache(ptr: *const u8, len: usize) {
    if len == 0 {
        return;
    }
    let ctr: u64;
    // SAFETY: Reading `ctr_el0` is permitted at EL0 on aarch64 Linux to query cache line sizes.
    unsafe {
        std::arch::asm!(
            "mrs {ctr}, ctr_el0",
            ctr = out(reg) ctr,
            options(nomem, nostack, preserves_flags)
        );
    }
    let dline = 4usize << ((ctr >> 16) & 0xf);
    let iline = 4usize << (ctr & 0xf);
    let start = ptr.addr();
    let end = start.saturating_add(len);

    // 1. Clean data cache lines to PoU (`dc cvau`).
    let mut addr = start & !(dline - 1);
    while addr < end {
        // SAFETY: `addr` lies in the same mapped page(s) as `[ptr, ptr + len)`, which are
        // readable; `dc cvau` is enabled at EL0 on Linux aarch64.
        unsafe {
            std::arch::asm!(
                "dc cvau, {addr}",
                addr = in(reg) addr,
                options(nostack, preserves_flags)
            );
        }
        addr += dline;
    }

    // 2. Ensure data-cache cleans complete before instruction-cache invalidation.
    // SAFETY: Barrier instruction with no memory aliasing requirements.
    unsafe {
        std::arch::asm!("dsb ish", options(nostack, preserves_flags));
    }

    // 3. Invalidate instruction cache lines to PoU (`ic ivau`).
    let mut addr = start & !(iline - 1);
    while addr < end {
        // SAFETY: `addr` lies in the same mapped page(s) as `[ptr, ptr + len)`, which are
        // readable; `ic ivau` is enabled at EL0 on Linux aarch64.
        unsafe {
            std::arch::asm!(
                "ic ivau, {addr}",
                addr = in(reg) addr,
                options(nostack, preserves_flags)
            );
        }
        addr += iline;
    }

    // 4. Wait for invalidations to complete and synchronize the instruction pipeline.
    // SAFETY: Architectural barrier sequence required before executing modified code.
    unsafe {
        std::arch::asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::*;

    #[test]
    fn code_buffer_emits_and_executes_aarch64_code() {
        let mut buf = CodeBuffer::new();
        assert!(buf.page_size().is_power_of_two());
        assert!(buf.page_size() >= 4096);

        // add w0, w0, w1; ret
        let add_bytes: Vec<u8> = [0x0b01_0000u32, 0xd65f_03c0]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        let ptr = buf.emit(&add_bytes).expect("emit succeeds");
        // SAFETY: `ptr` points to a valid RX aarch64 function matching `extern "C" fn(u32, u32) -> u32`.
        let add_fn: extern "C" fn(u32, u32) -> u32 = unsafe { std::mem::transmute(ptr) };
        assert_eq!(add_fn(17, 25), 42);
        assert_eq!(add_fn(u32::MAX, 1), 0);

        // Reset and emit different code at the same address to verify icache flush.
        buf.reset();
        // sub w0, w0, w1; ret
        let sub_bytes: Vec<u8> = [0x4b01_0000u32, 0xd65f_03c0]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        let ptr2 = buf.emit(&sub_bytes).expect("re-emit after reset succeeds");
        assert_eq!(ptr, ptr2);
        // SAFETY: `ptr2` points to freshly flushed RX aarch64 code matching the signature.
        let sub_fn: extern "C" fn(u32, u32) -> u32 = unsafe { std::mem::transmute(ptr2) };
        assert_eq!(sub_fn(100, 58), 42);
    }

    #[test]
    fn code_buffer_reports_rx_protect_failure_and_recovers_after_discard() {
        let mut buf = CodeBuffer::new();
        let ret_42: Vec<u8> = [0x5280_0540u32, 0xd65f_03c0] // mov w0, #42; ret
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        let ptr1 = buf.emit(&ret_42).expect("first emit succeeds");
        // SAFETY: `ptr1` is valid RX code returning 42.
        let f1: extern "C" fn() -> u32 = unsafe { std::mem::transmute(ptr1) };
        assert_eq!(f1(), 42);

        // Inject an RW->RX failure on the shared page.
        buf.fail_next_rx_mprotect();
        let err = buf
            .emit(&ret_42)
            .expect_err("injected RX failure must return ProtectFailed");
        assert!(matches!(err, BufferError::ProtectFailed { .. }));

        // Discard the poisoned mapping and verify fresh emission works cleanly.
        buf.discard_all();
        let ptr2 = buf.emit(&ret_42).expect("emit after discard succeeds");
        // SAFETY: `ptr2` is valid RX code on a fresh chunk.
        let f2: extern "C" fn() -> u32 = unsafe { std::mem::transmute(ptr2) };
        assert_eq!(f2(), 42);
    }

    #[test]
    fn code_buffer_fills_one_range_and_gives_it_back() {
        let ret_42: Vec<u8> = [0x5280_0540u32, 0xd65f_03c0] // mov w0, #42; ret
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        for refused in [false, true] {
            let mut buf = CodeBuffer::in_one_range();
            buf.fail_reservation = refused;
            buf.chunk_bytes = buf.page_size;
            for _ in 0..3 {
                let mut code = Vec::new();
                for _ in 0..MAX_CHUNKS {
                    // One function to a chunk.
                    let mut bytes = ret_42.clone();
                    bytes.resize(buf.chunk_bytes, 0);
                    code.push(buf.emit(&bytes).expect("there is room"));
                }
                assert_eq!(buf.emit(&ret_42), Err(BufferError::Full));
                assert_eq!(buf.chunk_count(), MAX_CHUNKS);
                assert_eq!(buf.range.is_none(), refused);
                for (at, &ptr) in code.iter().enumerate() {
                    if !refused {
                        assert_eq!(ptr.addr(), code[0].addr() + at * buf.chunk_bytes);
                    }
                    // SAFETY: `ptr` is valid RX code returning 42.
                    let f: extern "C" fn() -> u32 = unsafe { std::mem::transmute(ptr) };
                    assert_eq!(f(), 42);
                }
                buf.patch_bytes(code[MAX_CHUNKS - 1].addr(), &0x5280_0560u32.to_le_bytes())
                    .expect("the last chunk can be patched");
                // SAFETY: The same function, which now returns 43.
                let f: extern "C" fn() -> u32 =
                    unsafe { std::mem::transmute(code[MAX_CHUNKS - 1]) };
                assert_eq!(f(), 43);
                buf.reset();
                assert!(buf.chunk_count() <= 1);
                assert_eq!(buf.used(), 0);
            }
        }
    }
}
