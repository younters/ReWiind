//! Loads a compiled object into this process and runs it. The entry and the outside functions
//! hold the code to the calling convention: registers it must keep hold known values, and those
//! a call may change come back changed.

use super::{Memory, Returned, outside, programs};
use crate::{Options, Target, compile};
use object::{Object, ObjectSection, ObjectSymbol, RelocationFlags, RelocationTarget};
use std::arch::naked_asm;
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{c_int, c_void};

unsafe extern "C" {
    fn mmap(
        at: *mut c_void,
        n: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        from: i64,
    ) -> *mut c_void;
    fn mprotect(at: *mut c_void, n: usize, prot: c_int) -> c_int;
    fn munmap(at: *mut c_void, n: usize) -> c_int;
    #[cfg(target_os = "macos")]
    fn sys_icache_invalidate(at: *mut c_void, n: usize);
    #[cfg(not(target_os = "macos"))]
    fn __clear_cache(from: *mut c_void, to: *mut c_void);
}

const READ_WRITE: c_int = 3;
const READ_EXECUTE: c_int = 5;
const PRIVATE_ANONYMOUS: c_int = if cfg!(target_os = "macos") {
    0x1002
} else {
    0x22
};

pub struct Loaded {
    at: *mut u8,
    size: usize,
    names: HashMap<String, usize>,
}

impl Drop for Loaded {
    fn drop(&mut self) {
        // SAFETY: the mapping is this struct's own, and nothing runs in it any more.
        unsafe { munmap(self.at.cast(), self.size) };
    }
}

const VENEER: usize = 32;

impl Loaded {
    pub fn new(text: &str) -> Result<Self, String> {
        let target = if cfg!(target_os = "macos") {
            Target::MacosArm64
        } else {
            Target::LinuxArm64
        };
        let made = compile(text, &Options { target, want: None })?;
        if let Some((name, why)) = made.rejected.first() {
            return Err(format!("{name} was not compiled: {why}"));
        }
        let file = object::File::parse(&*made.object).map_err(|e| e.to_string())?;
        // Sections one after another, then a veneer for each outside function.
        let mut image: Vec<u8> = Vec::new();
        let mut starts = HashMap::new();
        for section in file.sections() {
            image.resize(image.len().next_multiple_of(64), 0);
            starts.insert(section.index(), (image.len(), section.address()));
            image.extend(section.data().map_err(|e| e.to_string())?);
        }
        image.resize(image.len().next_multiple_of(64), 0);
        let veneers = image.len();
        for id in 0..programs::OUTSIDE.len() {
            // ldr x16, #16; ldr x17, #20; br x16
            for word in [0x5800_0090u32, 0x5800_00b1, 0xd61f_0200, 0xd503_201f] {
                image.extend(word.to_le_bytes());
            }
            image.extend((leave as *const () as u64).to_le_bytes());
            image.extend((id as u64).to_le_bytes());
        }
        let size = image.len().next_multiple_of(1 << 16);
        // SAFETY: a new mapping of our own.
        let at = unsafe {
            mmap(
                std::ptr::null_mut(),
                size,
                READ_WRITE,
                PRIVATE_ANONYMOUS,
                -1,
                0,
            )
        };
        if at as isize == -1 {
            return Err("no memory for the code".into());
        }
        let at = at.cast::<u8>();
        let mut names = HashMap::new();
        let mut places = HashMap::new();
        for symbol in file.symbols() {
            let name = symbol.name().map_err(|e| e.to_string())?;
            let name = name.strip_prefix('_').unwrap_or(name);
            let place = match symbol.section_index().and_then(|s| starts.get(&s)) {
                Some((start, base)) => start + (symbol.address() - base) as usize,
                None => match programs::OUTSIDE.iter().position(|o| o.name == name) {
                    Some(id) => veneers + id * VENEER,
                    None => continue,
                },
            };
            places.insert(symbol.index(), place);
            names.insert(name.to_owned(), place);
        }
        for section in file.sections() {
            let start = starts[&section.index()].0;
            for (offset, r) in section.relocations() {
                let RelocationTarget::Symbol(symbol) = r.target() else {
                    return Err(format!("relocation {r:?}"));
                };
                let to = places.get(&symbol).ok_or("a symbol is nowhere")?;
                apply(
                    &mut image,
                    start + offset as usize,
                    *to,
                    at as usize,
                    r.flags(),
                )?;
            }
        }
        // SAFETY: the mapping holds the image, nothing else knows of it yet, and it becomes
        // executable only once written.
        let ready = unsafe {
            at.copy_from_nonoverlapping(image.as_ptr(), image.len());
            #[cfg(target_os = "macos")]
            sys_icache_invalidate(at.cast(), size);
            #[cfg(not(target_os = "macos"))]
            __clear_cache(at.cast(), at.add(size).cast());
            mprotect(at.cast(), size, READ_EXECUTE)
        };
        let loaded = Loaded { at, size, names };
        if ready != 0 {
            return Err("the code cannot be made executable".into());
        }
        Ok(loaded)
    }

    /// Calls a function with the state and six 32-bit arguments.
    pub fn run(
        &self,
        name: &str,
        args: &[u64; 6],
        mut memory: Memory,
    ) -> Result<super::End, String> {
        let state = memory.state.as_mut_ptr() as u64;
        let mut ints = [state; 8];
        ints[1..7].copy_from_slice(args);
        let mut kept = [0u64; 18];
        MEMORY.set(&raw mut memory);
        // SAFETY: `enter` follows the C convention, and the code was checked to be ours. The
        // programs stay inside the memory they are given.
        let result = unsafe {
            let code = self.at.add(self.names[name]);
            enter(code, ints.as_ptr(), kept.as_mut_ptr())
        };
        MEMORY.set(std::ptr::null_mut());
        if let Some(n) = (0..18).find(|&n| kept[n] != KEPT + n as u64) {
            return Err(format!("register {n} of those to keep is {:x}", kept[n]));
        }
        Ok(memory.end(result))
    }
}

fn apply(
    image: &mut [u8],
    at: usize,
    to: usize,
    base: usize,
    flags: RelocationFlags,
) -> Result<(), String> {
    use object::{elf, macho};
    enum Fix {
        Branch,
        Page,
        PageOffset,
        Pointer,
    }
    let fix = match flags {
        RelocationFlags::MachO { r_type, .. } => match r_type {
            macho::ARM64_RELOC_BRANCH26 => Fix::Branch,
            macho::ARM64_RELOC_PAGE21 => Fix::Page,
            macho::ARM64_RELOC_PAGEOFF12 => Fix::PageOffset,
            macho::ARM64_RELOC_UNSIGNED => Fix::Pointer,
            other => return Err(format!("relocation {other:?}")),
        },
        RelocationFlags::Elf { r_type } => match r_type {
            elf::R_AARCH64_CALL26 | elf::R_AARCH64_JUMP26 => Fix::Branch,
            elf::R_AARCH64_ADR_PREL_PG_HI21 => Fix::Page,
            elf::R_AARCH64_ADD_ABS_LO12_NC => Fix::PageOffset,
            elf::R_AARCH64_ABS64 => Fix::Pointer,
            other => return Err(format!("relocation {other:?}")),
        },
        other => return Err(format!("relocation {other:?}")),
    };
    let word = u32::from_le_bytes(image[at..at + 4].try_into().map_err(|_| "short")?);
    let word = match fix {
        Fix::Pointer => {
            image[at..at + 8].copy_from_slice(&((base + to) as u64).to_le_bytes());
            return Ok(());
        }
        Fix::Branch => word | (to.wrapping_sub(at) >> 2) as u32 & 0x03ff_ffff,
        Fix::Page => {
            let pages = ((base + to) >> 12).wrapping_sub((base + at) >> 12) as u32;
            word | (pages & 3) << 29 | (pages >> 2 & 0x7_ffff) << 5
        }
        Fix::PageOffset => word | ((base + to) as u32 & 0xfff) << 10,
    };
    image[at..at + 4].copy_from_slice(&word.to_le_bytes());
    Ok(())
}

thread_local! {
    static MEMORY: Cell<*mut Memory> = const { Cell::new(std::ptr::null_mut()) };
}

const KEPT: u64 = 0x5afe;

/// Calls `code` with x0 to x7 from `args`, x19 to x28 and d8 to d15 holding `KEPT` and up, and
/// writes what those hold afterwards to `kept`.
#[unsafe(naked)]
unsafe extern "C" fn enter(code: *const u8, args: *const u64, kept: *mut u64) -> u64 {
    naked_asm!(
        "stp x29, x30, [sp, #-176]!",
        "mov x29, sp",
        "stp x19, x20, [sp, #16]",
        "stp x21, x22, [sp, #32]",
        "stp x23, x24, [sp, #48]",
        "stp x25, x26, [sp, #64]",
        "stp x27, x28, [sp, #80]",
        "stp d8, d9, [sp, #96]",
        "stp d10, d11, [sp, #112]",
        "stp d12, d13, [sp, #128]",
        "stp d14, d15, [sp, #144]",
        "str x2, [sp, #160]",
        "mov x16, x0",
        "mov x17, x1",
        "mov x19, #0x5afe",
        "add x20, x19, #1",
        "add x21, x19, #2",
        "add x22, x19, #3",
        "add x23, x19, #4",
        "add x24, x19, #5",
        "add x25, x19, #6",
        "add x26, x19, #7",
        "add x27, x19, #8",
        "add x28, x19, #9",
        "add x9, x19, #10",
        "fmov d8, x9",
        "add x9, x19, #11",
        "fmov d9, x9",
        "add x9, x19, #12",
        "fmov d10, x9",
        "add x9, x19, #13",
        "fmov d11, x9",
        "add x9, x19, #14",
        "fmov d12, x9",
        "add x9, x19, #15",
        "fmov d13, x9",
        "add x9, x19, #16",
        "fmov d14, x9",
        "add x9, x19, #17",
        "fmov d15, x9",
        "ldp x0, x1, [x17]",
        "ldp x2, x3, [x17, #16]",
        "ldp x4, x5, [x17, #32]",
        "ldp x6, x7, [x17, #48]",
        "blr x16",
        "ldr x9, [x29, #160]",
        "stp x19, x20, [x9]",
        "stp x21, x22, [x9, #16]",
        "stp x23, x24, [x9, #32]",
        "stp x25, x26, [x9, #48]",
        "stp x27, x28, [x9, #64]",
        "stp d8, d9, [x9, #80]",
        "stp d10, d11, [x9, #96]",
        "stp d12, d13, [x9, #112]",
        "stp d14, d15, [x9, #128]",
        "mov sp, x29",
        "ldp x19, x20, [sp, #16]",
        "ldp x21, x22, [sp, #32]",
        "ldp x23, x24, [sp, #48]",
        "ldp x25, x26, [sp, #64]",
        "ldp x27, x28, [sp, #80]",
        "ldp d8, d9, [sp, #96]",
        "ldp d10, d11, [sp, #112]",
        "ldp d12, d13, [sp, #128]",
        "ldp d14, d15, [sp, #144]",
        "ldp x29, x30, [sp], #176",
        "ret",
    )
}

/// Where the veneers go, with the outside function's number in x17. Hands the arguments to
/// `answer`, returns what it leaves in their place and ruins every other register a call may.
#[unsafe(naked)]
unsafe extern "C" fn leave() {
    naked_asm!(
        "stp x29, x30, [sp, #-144]!",
        "mov x29, sp",
        "stp x0, x1, [sp, #16]",
        "stp x2, x3, [sp, #32]",
        "stp x4, x5, [sp, #48]",
        "stp x6, x7, [sp, #64]",
        "stp d0, d1, [sp, #80]",
        "stp d2, d3, [sp, #96]",
        "stp d4, d5, [sp, #112]",
        "stp d6, d7, [sp, #128]",
        "mov x0, x17",
        "add x1, sp, #16",
        "bl {answer}",
        "ldp x0, x1, [sp, #16]",
        "ldr d0, [sp, #80]",
        "mov x9, #0xbad0",
        "movk x9, #0xbad, lsl #32",
        "add x2, x9, #2",
        "add x3, x9, #3",
        "add x4, x9, #4",
        "add x5, x9, #5",
        "add x6, x9, #6",
        "add x7, x9, #7",
        "add x8, x9, #8",
        "add x10, x9, #10",
        "add x11, x9, #11",
        "add x12, x9, #12",
        "add x13, x9, #13",
        "add x14, x9, #14",
        "add x15, x9, #15",
        "add x16, x9, #16",
        "add x17, x9, #17",
        "dup v1.2d, x9",
        "dup v2.2d, x9",
        "dup v3.2d, x9",
        "dup v4.2d, x9",
        "dup v5.2d, x9",
        "dup v6.2d, x9",
        "dup v7.2d, x9",
        "mov v8.d[1], x9",
        "mov v9.d[1], x9",
        "mov v10.d[1], x9",
        "mov v11.d[1], x9",
        "mov v12.d[1], x9",
        "mov v13.d[1], x9",
        "mov v14.d[1], x9",
        "mov v15.d[1], x9",
        "dup v16.2d, x9",
        "dup v17.2d, x9",
        "dup v18.2d, x9",
        "dup v19.2d, x9",
        "dup v20.2d, x9",
        "dup v21.2d, x9",
        "dup v22.2d, x9",
        "dup v23.2d, x9",
        "dup v24.2d, x9",
        "dup v25.2d, x9",
        "dup v26.2d, x9",
        "dup v27.2d, x9",
        "dup v28.2d, x9",
        "dup v29.2d, x9",
        "dup v30.2d, x9",
        "dup v31.2d, x9",
        "ldp x29, x30, [sp], #144",
        "ret",
        answer = sym answer,
    )
}

/// The first eight integer and eight float arguments, as `leave` stored them.
#[repr(C)]
struct Args {
    ints: [u64; 8],
    doubles: [f64; 8],
}

extern "C" fn answer(id: usize, args: &mut Args) {
    // SAFETY: `run` set this to memory that outlives the call it makes, and only reads it
    // again afterwards.
    let memory = unsafe { &mut *MEMORY.get() };
    let Returned { ints, double } = outside(memory, id, &args.ints, &args.doubles);
    args.ints[..2].copy_from_slice(&ints);
    args.doubles[0] = double;
}
