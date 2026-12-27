// Linked only into the disposable reference build. The original process owns
// mappings, services and timing. Every interpreter step crosses this boundary.
use crate::{
    Memory,
    core::{Core, memory_fault},
};
use porpoise_ppc::Cpu;
use serde_json::{Value, json};

#[repr(C)]
struct Window {
    address: u32,
    size: u32,
    write: u32,
    unit: u32,
    permitted: u32,
    reservation: u32,
    data: [u8; 128],
}

const _: () = assert!(size_of::<Window>() == 152 && size_of::<Cpu>() == 4832);

#[link(name = "cafe", kind = "static")]
unsafe extern "C" {
    fn rewiind_cafe_reset(cpu: &mut Cpu, pc: u32, lr: u32, application: u32);
    fn rewiind_cafe_prepare(cpu: &mut Cpu, word: u32, window: &mut Window);
    fn rewiind_cafe_step(
        cpu: &mut Cpu,
        cycles: u64,
        id: u32,
        word: u32,
        window: &mut Window,
        reason: *mut u8,
        len: usize,
    ) -> u64;
    fn rewiind_cafe_object(
        data: *const u8,
        len: usize,
        entry: u32,
        version: u32,
        count: u64,
    ) -> u32;
    fn rewiind_cafe_frame(data: *const u8, len: usize, block: *const u8, size: usize) -> u32;
    fn rewiind_cafe_field(kind: u8, value: u32, site: u32) -> u64;
    fn blood_last_trap_code() -> i32;
}

fn checked() {
    // SAFETY: retrieves the current thread's last Blood error.
    assert_eq!(unsafe { blood_last_trap_code() }, 0, "Blood runtime trap");
}

pub fn reset(cpu: &mut Cpu, pc: u32, lr: u32, application: bool) {
    // SAFETY: both Cpu definitions have the same C layout and unique borrow.
    unsafe { rewiind_cafe_reset(cpu, pc, lr, application.into()) };
    checked();
}

impl Window {
    fn prepare(&mut self, memory: &Memory) {
        self.reservation = memory.reservation.unwrap_or(u32::MAX);
        if self.size == 0 {
            return;
        }
        assert!(self.size <= 128 && self.unit > 0 && self.size % self.unit == 0);
        let write = self.write != 0;
        for (i, lane) in self.data[..self.size as usize]
            .chunks_mut(self.unit as usize)
            .enumerate()
        {
            let address = self.address.wrapping_add(i as u32 * self.unit);
            if !memory.check(address, lane.len(), write) || (!write && !memory.read(address, lane))
            {
                return;
            }
        }
        self.permitted = 1;
    }

    fn commit(&self, memory: &mut Memory) {
        memory.reservation = (self.reservation != u32::MAX).then_some(self.reservation);
        if self.size == 0 || self.write == 0 {
            return;
        }
        for (i, lane) in self.data[..self.size as usize]
            .chunks(self.unit as usize)
            .enumerate()
        {
            assert!(memory.write(self.address.wrapping_add(i as u32 * self.unit), lane));
        }
    }
}

pub fn step(core: &mut Core) -> Result<Option<(u32, usize, bool)>, Value> {
    let pc = core.cpu.pc;
    let word = core.memory.fetch(pc).ok_or_else(|| {
        memory_fault(
            if pc % 4 == 0 { "memory" } else { "alignment" },
            pc,
            4,
            "execute",
        )
    })?;
    let mut window = Window {
        address: 0,
        size: 0,
        write: 0,
        unit: 0,
        permitted: 0,
        reservation: 0,
        data: [0; 128],
    };
    // SAFETY: the generated C ABI uses synchronous, disjoint borrows only.
    unsafe { rewiind_cafe_prepare(&mut core.cpu, word, &mut window) };
    checked();
    window.prepare(&core.memory);
    let mut buf = [0; 64];
    // SAFETY: same borrows, plus a writable slice of exactly buf.len() bytes.
    let n = unsafe {
        rewiind_cafe_step(
            &mut core.cpu,
            core.cycles,
            core.core_id,
            word,
            &mut window,
            buf.as_mut_ptr(),
            buf.len(),
        )
    };
    checked();
    let (address, length, write) = (window.address, window.size as usize, window.write != 0);
    if n != 0 {
        let kind = std::str::from_utf8(&buf[..n as usize]).expect("ASCII fault");
        return Err(match kind {
            "alignment" | "memory" => {
                memory_fault(kind, address, length, if write { "write" } else { "read" })
            }
            "syscall" => json!({"kind":kind, "r0":core.cpu.gpr[0]}),
            _ => json!({"kind":kind}),
        });
    }
    window.commit(&mut core.memory);
    core.caller = pc;
    core.cycles += 1;
    Ok((length > 0).then_some((address, length, write)))
}

pub fn object(data: &[u8], entry: u32, version: u32, count: usize) {
    // SAFETY: the input slice stays live and immutable throughout the call.
    let status =
        unsafe { rewiind_cafe_object(data.as_ptr(), data.len(), entry, version, count as u64) };
    checked();
    assert_eq!(status, 0, "Blood rejected or disagreed with a Café module");
}

pub fn frame(data: &[u8], block: &[u8]) {
    // SAFETY: both slices stay live and immutable throughout the call.
    let status =
        unsafe { rewiind_cafe_frame(data.as_ptr(), data.len(), block.as_ptr(), block.len()) };
    checked();
    assert_eq!(status, 0, "Blood rejected or disagreed with a WUA block");
}

pub fn field(kind: u8, value: u32, site: u32) -> Result<(u32, usize), &'static str> {
    // SAFETY: scalar arguments and return, with no shared storage.
    let packed = unsafe { rewiind_cafe_field(kind, value, site) };
    checked();
    match (packed >> 32) as usize {
        0 => Err("unsupported_relocation"),
        width @ (2 | 4) => Ok((packed as u32, width)),
        _ => panic!("unexpected Blood relocation width"),
    }
}
