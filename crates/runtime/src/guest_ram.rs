//! Guest RAM, and the view of the whole guest address space that Play loads read
//! (spec 05 section 5).
//!
//! A view is 4 GiB of host addresses, one per guest address, all of them readable. RAM lies
//! where translated addresses show it: MEM1 at 0x8000_0000 and 0xC000_0000, the directly
//! mapped part of MEM2 at 0x9000_0000 and 0xD000_0000. Every other byte is `PATTERN`. So a load
//! may read first and test afterwards: a value that is all `PATTERN` is perhaps not RAM, and
//! the load then goes out of line, where the runtime decides. No load can fault, and none
//! touches a device. RAM has one set of bytes, whichever address reads or writes it.
use std::ops::{Deref, DerefMut};

/// What every byte outside RAM reads as. Repeated, it is an ARM logical immediate, and it is
/// the same for every width and alignment.
pub const PATTERN: u8 = 0xe1;
pub(crate) const MEM1_LEN: usize = 0x0180_0000;
const MEM2_LEN: usize = 0x0400_0000;

/// The smallest stretch between two mapped banks of a view, from the end of MEM1 to MEM2 in
/// the same mirror; every other gap is longer. The first and the last access of a span
/// shorter than this are both in RAM only if they are in one bank, with all that is between.
pub const VIEW_GAP: u32 = 0x9000_0000 - (0x8000_0000 + MEM1_LEN as u32);

/// What the player reads when the system refuses a view. Building the game again would not help.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const NO_ROOM: &str = "The system did not give this game the 8 GB of addresses it needs. \
     They take no memory. Remove a limit on virtual memory, or restart the computer.";

/// One bank of guest RAM: a slice of bytes that never moves.
pub(crate) struct GuestRam {
    start: *mut u8,
    len: usize,
    owner: Owner,
}

enum Owner {
    Heap(#[allow(dead_code)] Vec<u8>),
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    View(std::sync::Arc<host::View>),
}

// SAFETY: The bytes are owned like those of a `Vec<u8>`. The view holds them at further
// addresses, which only translated code of the machine that owns them reads.
unsafe impl Send for GuestRam {}
// SAFETY: As above; a shared reference only reads.
unsafe impl Sync for GuestRam {}

impl GuestRam {
    fn heap(len: usize) -> Self {
        let mut bytes = vec![0; len];
        Self {
            start: bytes.as_mut_ptr(),
            len,
            owner: Owner::Heap(bytes),
        }
    }

    /// MEM1, and MEM2 on a Wii. Only a Wii has a view: Play code reads through one where there
    /// are two banks.
    pub(crate) fn banks(wii: bool) -> (Self, Self) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if wii {
            match host::View::new() {
                Ok((view, mem1, mem2)) => {
                    let view = std::sync::Arc::new(view);
                    let bank = |start, len| Self {
                        start,
                        len,
                        owner: Owner::View(view.clone()),
                    };
                    return (bank(mem1, MEM1_LEN), bank(mem2, MEM2_LEN));
                }
                // Play code cannot run without it: `Machine::install` says so.
                Err(error) => eprintln!("alchemii: {error}"),
            }
        }
        (
            Self::heap(MEM1_LEN),
            Self::heap(if wii { MEM2_LEN } else { 0 }),
        )
    }

    /// The addresses of the view that shows RAM and of the one that shows none, or zeros
    /// where there are none.
    pub(crate) fn views(&self) -> (u64, u64) {
        match &self.owner {
            Owner::Heap(_) => (0, 0),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Owner::View(view) => (view.address(), view.empty),
        }
    }

    #[cfg(test)]
    pub(crate) fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len);
    }
}

impl Deref for GuestRam {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: `start` and `len` are the owner's bytes, initialised to zero.
        unsafe { std::slice::from_raw_parts(self.start, self.len) }
    }
}

impl DerefMut for GuestRam {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: As for `deref`, borrowed uniquely.
        unsafe { std::slice::from_raw_parts_mut(self.start, self.len) }
    }
}

impl PartialEq for GuestRam {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

/// Whether this process can have a view, or why not. Built Wii games read through one, and the
/// code has no other way: the reservation is the only thing that makes a load safe.
pub fn available() -> Result<(), String> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return host::View::new().map(drop);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err("this system has no view of guest memory".to_owned())
}

/// Every length and address here is a multiple of 4 MiB, so any host page size will do.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod host {
    use super::{MEM1_LEN, MEM2_LEN, PATTERN};
    use crate::memory::MEM2_FAST_LEN;
    use std::ffi::c_void;
    use std::sync::OnceLock;

    const SPACE: usize = 1 << 32;
    /// The pattern in host memory, shown again and again over a view. A load at the last
    /// guest address may read past 4 GiB, so a view has one more of it.
    const TILE: usize = 16 << 20;

    const READ: i32 = 1;
    const WRITE: i32 = 2;
    const PRIVATE: i32 = 2;
    #[cfg(target_os = "macos")]
    const ANONYMOUS: i32 = 0x1000;
    #[cfg(target_os = "macos")]
    const NO_RESERVE: i32 = 0x40;
    #[cfg(target_os = "linux")]
    const ANONYMOUS: i32 = 0x20;
    #[cfg(target_os = "linux")]
    const NO_RESERVE: i32 = 0x4000;

    unsafe extern "C" {
        fn mmap(
            at: *mut c_void,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            off: isize,
        ) -> *mut c_void;
        fn munmap(at: *mut c_void, len: usize) -> i32;
    }

    fn mapped(at: *mut c_void, what: &str, len: usize) -> Result<*mut u8, String> {
        if at as usize == usize::MAX {
            let error = std::io::Error::last_os_error();
            return Err(format!("cannot {what} {} MiB: {error}", len >> 20));
        }
        Ok(at.cast())
    }

    /// Host addresses, unmapped when dropped.
    struct Range(*mut u8, usize);

    impl Drop for Range {
        fn drop(&mut self) {
            // SAFETY: The range is this value's own, and no reference outlives it.
            unsafe { munmap(self.0.cast(), self.1) };
        }
    }

    // SAFETY: A range is plain memory, not tied to a thread.
    unsafe impl Send for Range {}
    // SAFETY: As above.
    unsafe impl Sync for Range {}

    impl Range {
        /// Addresses with nothing behind them.
        fn reserve(len: usize) -> Result<Self, String> {
            let flags = PRIVATE | ANONYMOUS | NO_RESERVE;
            // SAFETY: A new mapping, wherever the host puts it.
            let at = unsafe { mmap(std::ptr::null_mut(), len, 0, flags, -1, 0) };
            Ok(Self(mapped(at, "reserve addresses for", len)?, len))
        }

        /// Show the first `len` bytes of `memory` at `at` in this range.
        fn show(&self, at: usize, memory: &Memory, len: usize, write: bool) -> Result<(), String> {
            assert!(at + len <= self.1 && len <= memory.bytes.1);
            // SAFETY: Inside this range, which nothing refers to yet.
            unsafe { memory.show(self.0.add(at), len, write) }
        }
    }

    /// Zeroed memory that can be shown at more addresses than one.
    struct Memory {
        bytes: Range,
        #[cfg(target_os = "linux")]
        file: std::os::fd::OwnedFd,
    }

    #[cfg(target_os = "macos")]
    impl Memory {
        fn new(len: usize) -> Result<Self, String> {
            let flags = PRIVATE | ANONYMOUS;
            // SAFETY: A new mapping, wherever the host puts it.
            let at = unsafe { mmap(std::ptr::null_mut(), len, READ | WRITE, flags, -1, 0) };
            Ok(Self {
                bytes: Range(mapped(at, "map", len)?, len),
            })
        }

        /// # Safety
        /// `[at, at + len)` is the caller's, and nothing refers to it.
        unsafe fn show(&self, at: *mut u8, len: usize, write: bool) -> Result<(), String> {
            const OVERWRITE: i32 = 0x4000;
            const INHERIT_NONE: u32 = 2;
            unsafe extern "C" {
                static mach_task_self_: u32;
                fn mprotect(at: *mut c_void, len: usize, prot: i32) -> i32;
                fn mach_vm_remap(
                    target: u32,
                    address: *mut u64,
                    size: u64,
                    mask: u64,
                    flags: i32,
                    source: u32,
                    from: u64,
                    copy: i32,
                    current: *mut i32,
                    maximum: *mut i32,
                    inheritance: u32,
                ) -> i32;
            }
            let mut address = at as u64;
            let (mut current, mut maximum) = (0, 0);
            // SAFETY: The caller owns the target, and the source is this memory. Without a
            // copy both show the same pages.
            let failed = unsafe {
                mach_vm_remap(
                    mach_task_self_,
                    &mut address,
                    len as u64,
                    0,
                    OVERWRITE,
                    mach_task_self_,
                    self.bytes.0 as u64,
                    0,
                    &mut current,
                    &mut maximum,
                    INHERIT_NONE,
                )
            };
            if failed != 0 {
                return Err(format!("cannot map guest memory twice: error {failed}"));
            }
            // SAFETY: The mapping just made.
            if !write && unsafe { mprotect(at.cast(), len, READ) } != 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            Ok(())
        }
    }

    #[cfg(target_os = "linux")]
    impl Memory {
        fn new(len: usize) -> Result<Self, String> {
            use std::os::fd::{AsRawFd, FromRawFd};
            const CLOSE_ON_EXEC: u32 = 1;
            unsafe extern "C" {
                fn memfd_create(name: *const std::ffi::c_char, flags: u32) -> i32;
            }
            // SAFETY: The name is a C string.
            let file = unsafe { memfd_create(c"guest memory".as_ptr(), CLOSE_ON_EXEC) };
            if file < 0 {
                let error = std::io::Error::last_os_error();
                return Err(format!("cannot make guest memory: {error}"));
            }
            // SAFETY: A new descriptor that nothing else owns.
            let file = unsafe { std::fs::File::from_raw_fd(file) };
            file.set_len(len as u64)
                .map_err(|error| format!("cannot make guest memory: {error}"))?;
            // SAFETY: A new mapping, wherever the host puts it.
            let at = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    len,
                    READ | WRITE,
                    SHARED,
                    file.as_raw_fd(),
                    0,
                )
            };
            Ok(Self {
                bytes: Range(mapped(at, "map", len)?, len),
                file: file.into(),
            })
        }

        /// # Safety
        /// `[at, at + len)` is the caller's, and nothing refers to it.
        unsafe fn show(&self, at: *mut u8, len: usize, write: bool) -> Result<(), String> {
            use std::os::fd::AsRawFd;
            const FIXED: i32 = 0x10;
            let prot = if write { READ | WRITE } else { READ };
            // SAFETY: The caller owns the target.
            let at = unsafe {
                mmap(
                    at.cast(),
                    len,
                    prot,
                    SHARED | FIXED,
                    self.file.as_raw_fd(),
                    0,
                )
            };
            mapped(at, "map guest memory twice,", len).map(drop)
        }
    }

    #[cfg(target_os = "linux")]
    const SHARED: i32 = 1;

    /// 4 GiB that read as the pattern everywhere, and cannot be written.
    fn blank() -> Result<Range, String> {
        static TILES: OnceLock<Result<Memory, String>> = OnceLock::new();
        let tile = TILES
            .get_or_init(|| {
                let tile = Memory::new(TILE)?;
                // SAFETY: The whole new memory.
                unsafe { tile.bytes.0.write_bytes(PATTERN, TILE) };
                Ok(tile)
            })
            .as_ref()
            .map_err(Clone::clone)?;
        let view = Range::reserve(SPACE + TILE)?;
        for at in (0..SPACE + TILE).step_by(TILE) {
            view.show(at, tile, TILE, false)?;
        }
        Ok(view)
    }

    /// The view without RAM, for as long as translation is off. All machines share it.
    pub(super) fn empty() -> Result<u64, String> {
        static EMPTY: OnceLock<Result<Range, String>> = OnceLock::new();
        let view = EMPTY.get_or_init(blank).as_ref().map_err(Clone::clone)?;
        Ok(view.0 as u64)
    }

    pub(super) struct View {
        space: Range,
        _mem1: Memory,
        _mem2: Memory,
        pub empty: u64,
    }

    impl View {
        /// A view with zeroed RAM, and where MEM1 and MEM2 are.
        pub(super) fn new() -> Result<(Self, *mut u8, *mut u8), String> {
            #[cfg(test)]
            if super::tests::REFUSE.get() {
                return Err("refused by a test".to_owned());
            }
            let empty = empty()?;
            let space = blank()?;
            let first = Memory::new(MEM1_LEN)?;
            for at in [0x8000_0000, 0xc000_0000] {
                space.show(at, &first, MEM1_LEN, true)?;
            }
            // The runtime uses the addresses translated code uses, so a page has one
            // translation in the host.
            // SAFETY: Inside the range.
            let mem1 = unsafe { space.0.add(0x8000_0000) };
            // The view ends before the part of MEM2 that is not directly mapped, so the
            // runtime sees the bank at a place of its own.
            let second = Memory::new(MEM2_LEN)?;
            for at in [0x9000_0000, 0xd000_0000] {
                space.show(at, &second, MEM2_FAST_LEN, true)?;
            }
            let mem2 = second.bytes.0;
            let view = Self {
                space,
                _mem1: first,
                _mem2: second,
                empty,
            };
            Ok((view, mem1, mem2))
        }

        pub(super) fn address(&self) -> u64 {
            self.space.0 as u64
        }
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
pub(crate) mod tests;
