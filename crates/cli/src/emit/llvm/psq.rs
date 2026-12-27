//! Paired loads and stores that the inline float paths of Play v2 leave: integer lanes, and
//! floats that go to the graphics port.
//!
//! A module holds one function for each of the four forms. The quantizer's type and the class
//! of the address are looked at when it runs. What has no quick way goes to `pprt_psq_load`
//! or `pprt_psq_store`, with nothing done yet, so the runtime stays the only place that knows
//! all the rules. The caller has written the register to the machine, and reads it back.

use super::PlayConfig;
use alchemii_runtime::region_abi::Layout;

/// The function for a load or store of one lane or both.
pub(super) fn name(store: bool, single: bool) -> &'static str {
    match (store, single) {
        (false, false) => "play_psq_load",
        (false, true) => "play_psq_load_single",
        (true, false) => "play_psq_store",
        (true, true) => "play_psq_store_single",
    }
}

/// The start of a function, up to where `%control` holds the quantizer's half in its low bits.
const CONTROL: &str = "  %gqr64 = zext i32 %gqr to i64
  %gqr_by = shl i64 %gqr64, 2
  %gqrs = getelementptr inbounds i8, ptr %m, i64 {gqrs}
  %gqr_at = getelementptr inbounds i8, ptr %gqrs, i64 %gqr_by
  %both = load i32, ptr %gqr_at, align 4
";

/// Where the register is.
const REGISTER: &str = "  %register64 = zext i32 %register to i64
  %fpr_by = shl i64 %register64, 4
  %fprs = getelementptr inbounds i8, ptr %m, i64 {fpr}
  %lane0 = getelementptr inbounds i8, ptr %fprs, i64 %fpr_by
  %lane1 = getelementptr inbounds i8, ptr %lane0, i64 8
";

const REGISTER_AGAIN: &str = "  %port_register = zext i32 %register to i64
  %port_fpr_by = shl i64 %port_register, 4
  %port_fprs = getelementptr inbounds i8, ptr %m, i64 {fpr}
  %port_lane0 = getelementptr inbounds i8, ptr %port_fprs, i64 %port_fpr_by
";

/// A load of integers from RAM that no screen copy is still on its way to.
const LOAD: &str = "
define internal i32 @{name}(ptr noalias noundef nonnull %m, i32 %address, i32 %register, i32 %gqr) cold noinline nounwind {
start:
{control}  %control = lshr i32 %both, 16
  %type = and i32 %control, 4
  %integer = icmp ne i32 %type, 0
  %folded = and i32 %address, -1073741825
  %mask_at = getelementptr inbounds i8, ptr %m, i64 {fast_mem_mask}
  %mask8 = load i8, ptr %mask_at, align 1
  %mask = zext i8 %mask8 to i32
  %offset1 = sub i32 %folded, -2147483648
  %inside1 = icmp ule i32 %offset1, {last1}
  %bit1 = and i32 %mask, {read1}
  %enabled1 = icmp ne i32 %bit1, 0
  %direct1 = and i1 %inside1, %enabled1
  %quick1 = and i1 %direct1, %integer
{bank}  %line64 = zext i32 %line to i64
  %lines_at = getelementptr inbounds i8, ptr %m, i64 {copy_lines}
  %lines = load ptr, ptr %lines_at, align 8
  %copy_at = getelementptr inbounds i8, ptr %lines, i64 %line64
  %copy = load i8, ptr %copy_at, align 1
  %settled = icmp eq i8 %copy, 0
  %within = and i32 %offset, {line_mask}
  %whole = icmp ule i32 %within, {line_last}
  %still = and i1 %settled, %whole
  br i1 %still, label %read, label %slow, !prof !6
read:
  %base = load ptr, ptr %base_at, align 8
  %offset64 = zext i32 %offset to i64
  %from = getelementptr inbounds i8, ptr %base, i64 %offset64
  %half_bit = and i32 %control, 1
  %half = icmp ne i32 %half_bit, 0
  br i1 %half, label %halves, label %bytes
{read}join:
  %first = phi i32 [ %byte0, %bytes ], [ %half0, %halves ]
{second}  %sign_bit = phi i32 [ 128, %bytes ], [ 32768, %halves ]
  %signed_bit = and i32 %control, 2
  %signed = icmp ne i32 %signed_bit, 0
  %sign = select i1 %signed, i32 %sign_bit, i32 0
  %scale_up = shl i32 %control, 18
  %scale = ashr i32 %scale_up, 26
  %exponent = sub i32 1023, %scale
  %exponent64 = zext i32 %exponent to i64
  %factor_bits = shl i64 %exponent64, 52
  %factor = bitcast i64 %factor_bits to double
{register}  %flip0 = xor i32 %first, %sign
  %int0 = sub i32 %flip0, %sign
  %float0 = sitofp i32 %int0 to double
  %value0 = fmul double %float0, %factor
{value1}  store double %value0, ptr %lane0, align 8
  store double %value1, ptr %lane1, align 8
  ret i32 1
slow:
  %done = call i32 @pprt_psq_load(ptr %m, i32 %address, i32 %register, i32 %gqr, i32 {single})
  ret i32 %done
}
";

const READ_PAIR: &str = "bytes:
  %bytes16 = load i16, ptr %from, align 1
  %bytes32 = zext i16 %bytes16 to i32
  %byte0 = and i32 %bytes32, 255
  %byte1 = lshr i32 %bytes32, 8
  br label %join
halves:
  %halves_raw = load i32, ptr %from, align 1
  %halves32 = call i32 @llvm.bswap.i32(i32 %halves_raw)
  %half0 = lshr i32 %halves32, 16
  %half1 = and i32 %halves32, 65535
  br label %join
";
const READ_ONE: &str = "bytes:
  %byte = load i8, ptr %from, align 1
  %byte0 = zext i8 %byte to i32
  br label %join
halves:
  %half_raw = load i16, ptr %from, align 1
  %half16 = call i16 @llvm.bswap.i16(i16 %half_raw)
  %half0 = zext i16 %half16 to i32
  br label %join
";
const VALUE_PAIR: &str = "  %flip1 = xor i32 %second, %sign
  %int1 = sub i32 %flip1, %sign
  %float1 = sitofp i32 %int1 to double
  %value1 = fmul double %float1, %factor
";
const VALUE_ONE: &str = "  %value1 = bitcast i64 4607182418800017408 to double
";

/// Which RAM it is, and the line of the map of screen copies. The Wii has two banks.
const TWO_BANKS: &str = "  %base1 = getelementptr inbounds i8, ptr %m, i64 {mem1}
  br i1 %quick1, label %ram, label %second_bank
second_bank:
  %offset2 = xor i32 %offset1, 268435456
  %inside2 = icmp ule i32 %offset2, {last2}
  %bit2 = and i32 %mask, {read2}
  %enabled2 = icmp ne i32 %bit2, 0
  %direct2 = and i1 %inside2, %enabled2
  %quick2 = and i1 %direct2, %integer
  %base2 = getelementptr inbounds i8, ptr %m, i64 {mem2}
  br i1 %quick2, label %ram, label %slow, !prof !6
ram:
  %offset = phi i32 [ %offset1, %start ], [ %offset2, %second_bank ]
  %base_at = phi ptr [ %base1, %start ], [ %base2, %second_bank ]
  %lines_before = phi i32 [ 0, %start ], [ {mem1_lines}, %second_bank ]
  %line_in = lshr i32 %offset, {line_shift}
  %line = add i32 %line_in, %lines_before
";
const ONE_BANK: &str = "  br i1 %quick1, label %ram, label %slow, !prof !6
ram:
  %offset = add i32 %offset1, 0
  %base_at = getelementptr inbounds i8, ptr %m, i64 {mem1}
  %line = lshr i32 %offset, {line_shift}
";

/// A store of integers to the locked cache while the runtime lets code store there itself, or
/// of floats to the graphics port, as `play_inline_gather` does others.
const STORE: &str = "
define internal i32 @{name}(ptr noalias noundef nonnull %m, i32 %address, i32 %register, i32 %gqr, i64 %time, i32 %pc) cold noinline nounwind {
start:
{control}  %type = and i32 %both, 7
  %float = icmp eq i32 %type, 0
  br i1 %float, label %floats, label %integers
integers:
  %offset = sub i32 %address, -536870912
  %in_cache = icmp ule i32 %offset, {last_locked}
  %known = icmp uge i32 %type, 4
  %cache_at = getelementptr inbounds i8, ptr %m, i64 {locked_stores}
  %cache = load i64, ptr %cache_at, align 8
  %open = icmp ne i64 %cache, 0
  %known_in = and i1 %known, %in_cache
  %direct = and i1 %known_in, %open
  br i1 %direct, label %lanes, label %slow, !prof !6
lanes:
{register}  %half_bit = and i32 %both, 1
  %half = icmp ne i32 %half_bit, 0
  %signed_bit = and i32 %both, 2
  %signed = icmp ne i32 %signed_bit, 0
  %most = select i1 %half, i32 65535, i32 255
  %most_signed = lshr i32 %most, 1
  %max = select i1 %signed, i32 %most_signed, i32 %most
  %least = xor i32 %most_signed, -1
  %min = select i1 %signed, i32 %least, i32 0
  %scale_up = shl i32 %both, 18
  %scale = ashr i32 %scale_up, 26
  %exponent = add i32 %scale, 1023
  %exponent64 = zext i32 %exponent to i64
  %factor_bits = shl i64 %exponent64, 52
  %factor = bitcast i64 %factor_bits to double
  %cached = inttoptr i64 %cache to ptr
  %offset64 = zext i32 %offset to i64
  %into = getelementptr inbounds i8, ptr %cached, i64 %offset64
  %wide0 = load i64, ptr %lane0, align 8
  %int0 = call i32 @quantized_integer(i64 %wide0, double %factor, i32 %min, i32 %max)
{lanes}floats:
  %port = sub i32 %address, -872382464
  %inside = icmp ule i32 %port, {last_port}
  %low = and i32 %address, 3
  %aligned = icmp eq i32 %low, 0
  %there = and i1 %inside, %aligned
  br i1 %there, label %port_armed, label %slow, !prof !6
port_armed:
  %gather_at = getelementptr inbounds i8, ptr %m, i64 {gather}
  %gather = load i64, ptr %gather_at, align 8
  %armed = icmp ne i64 %gather, 0
  br i1 %armed, label %room, label %slow, !prof !6
room:
  %buffer = getelementptr inbounds i8, ptr %m, i64 %gather
  %length_at = getelementptr inbounds i8, ptr %buffer, i64 {gather_len}
  %length = load i8, ptr %length_at, align 1
  %end = add i8 %length, {width}
  %fits = icmp ult i8 %end, 32
  br i1 %fits, label %append, label %slow, !prof !6
append:
{register_again}  %bits0 = load i64, ptr %port_lane0, align 8
  %single0 = call i32 @quantized_single(i64 %bits0)
{append}  %length64 = zext i8 %length to i64
  %to = getelementptr inbounds i8, ptr %buffer, i64 %length64
  store i{bits} %raw, ptr %to, align 1
  store i8 %end, ptr %length_at, align 1
  %count_by_at = getelementptr inbounds i8, ptr %m, i64 {gather_bytes}
  %count_by = load i64, ptr %count_by_at, align 8
  %count_at = getelementptr inbounds i8, ptr %m, i64 %count_by
  %count = load i64, ptr %count_at, align 8
  %counted = add i64 %count, {width}
  store i64 %counted, ptr %count_at, align 8
  ret i32 0
slow:
  %done = call i32 @pprt_psq_store(ptr %m, i32 %address, i32 %register, i32 %gqr, i32 {single}, i64 %time, i32 %pc)
  ret i32 %done
}
";
const APPEND_PAIR: &str = "  %port_lane1 = getelementptr inbounds i8, ptr %port_lane0, i64 8
  %bits1 = load i64, ptr %port_lane1, align 8
  %single1 = call i32 @quantized_single(i64 %bits1)
  %high32 = zext i32 %single0 to i64
  %high = shl i64 %high32, 32
  %low64 = zext i32 %single1 to i64
  %data = or i64 %high, %low64
  %raw = call i64 @llvm.bswap.i64(i64 %data)
";
const APPEND_ONE: &str = "  %raw = call i32 @llvm.bswap.i32(i32 %single0)
";

const LANES_PAIR: &str = "  %wide1 = load i64, ptr %lane1, align 8
  %int1 = call i32 @quantized_integer(i64 %wide1, double %factor, i32 %min, i32 %max)
  br i1 %half, label %halves, label %bytes
bytes:
  %byte0 = and i32 %int0, 255
  %byte1 = shl i32 %int1, 8
  %bytes32 = or i32 %byte0, %byte1
  %bytes16 = trunc i32 %bytes32 to i16
  store i16 %bytes16, ptr %into, align 1
  ret i32 0
halves:
  %half0 = shl i32 %int0, 16
  %half1 = and i32 %int1, 65535
  %halves32 = or i32 %half0, %half1
  %halves_raw = call i32 @llvm.bswap.i32(i32 %halves32)
  store i32 %halves_raw, ptr %into, align 1
  ret i32 0
";
const LANES_ONE: &str = "  br i1 %half, label %halves, label %bytes
bytes:
  %byte0 = trunc i32 %int0 to i8
  store i8 %byte0, ptr %into, align 1
  ret i32 0
halves:
  %half0 = trunc i32 %int0 to i16
  %half_raw = call i16 @llvm.bswap.i16(i16 %half0)
  store i16 %half_raw, ptr %into, align 1
  ret i32 0
";

/// The four functions, for a module that has the shared helpers of floats.
pub(super) fn functions(lay: &Layout, play: PlayConfig, wii: bool) -> String {
    let mut out = String::new();
    for single in [false, true] {
        // The widest access of the form: what ends closer to an edge than that goes the slow way.
        let widest = if single { 2 } else { 4 };
        let line = 1u32 << lay.copy_line_shift;
        let bank = if wii { TWO_BANKS } else { ONE_BANK };
        let texts = [
            ("bank", bank),
            ("control", CONTROL),
            ("register", REGISTER),
            ("register_again", REGISTER_AGAIN),
            ("lanes", if single { LANES_ONE } else { LANES_PAIR }),
            ("read", if single { READ_ONE } else { READ_PAIR }),
            (
                "second",
                if single {
                    ""
                } else {
                    "  %second = phi i32 [ %byte1, %bytes ], [ %half1, %halves ]\n"
                },
            ),
            ("value1", if single { VALUE_ONE } else { VALUE_PAIR }),
            ("append", if single { APPEND_ONE } else { APPEND_PAIR }),
        ];
        let width = if single { 4 } else { 8 };
        let numbers = [
            ("single", u32::from(single)),
            ("gqrs", lay.spr + 4 * 912),
            ("fpr", lay.fpr),
            ("fast_mem_mask", lay.fast_mem_mask),
            ("last1", 0x0180_0000 - widest),
            ("last2", lay.mem2_fast_len.saturating_sub(widest)),
            ("read1", lay.checked_read1),
            ("read2", lay.checked_read2),
            ("mem1", lay.mem1),
            ("mem2", lay.mem2),
            ("mem1_lines", lay.mem1_copy_lines),
            ("line_shift", lay.copy_line_shift),
            ("line_mask", line - 1),
            ("line_last", line - widest),
            ("copy_lines", lay.copy_lines),
            ("last_locked", 0x4000 - widest),
            ("locked_stores", play.play_lay.locked_stores),
            ("last_port", 32 - width),
            ("width", width),
            ("bits", 8 * width),
            ("gather", play.play_lay.gather),
            ("gather_len", play.play_lay.gather_len),
            ("gather_bytes", play.play_lay.gather_bytes),
        ];
        for (store, text) in [(false, LOAD), (true, STORE)] {
            let mut text = text.replace("{name}", name(store, single));
            for (key, value) in texts {
                text = text.replace(&format!("{{{key}}}"), value);
            }
            for (key, value) in numbers {
                text = text.replace(&format!("{{{key}}}"), &value.to_string());
            }
            out += &text;
        }
    }
    out
}

/// The functions, compiled and loaded, against the runtime's own on a second machine.
#[cfg(all(test, unix))]
#[allow(unsafe_code)]
mod tests {
    use super::*;
    use alchemii_ppc::{Access, HID2_LCE, HID2_PSE, MSR_DR, MSR_FP, State as _, Store};
    use alchemii_runtime::{
        Config, HardwareConfig, Host, Machine, NullBus, Profile, Stop,
        region_abi::{self, pprt_psq_load, pprt_psq_store},
    };
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::sync::atomic::{AtomicU32, Ordering};

    unsafe extern "C" {
        fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    type Load = extern "C" fn(&mut Machine, u32, u32, u32) -> u32;
    type Save = extern "C" fn(&mut Machine, u32, u32, u32, u64, u32) -> u32;
    /// What the stand-ins for the runtime's functions return.
    const SLOW: u32 = 77;

    struct Quick {
        load: [Load; 2],
        store: [Save; 2],
    }

    fn quick(wii: bool) -> Quick {
        let lay = region_abi::layout();
        let play = PlayConfig {
            play_lay: region_abi::play_layout(),
        };
        let mut text = String::from(super::super::PRELUDE);
        // The runtime's functions only say that they were called.
        let slow = |text: &str, name: &str| {
            let from = text.find(&format!("declare i32 @{name}(")).unwrap();
            let to = from + text[from..].find(" #0").unwrap();
            let head = text[from..to].replace("declare", "define internal");
            format!(
                "{}{head} {{\n  ret i32 {SLOW}\n}}{}",
                &text[..from],
                &text[to + 3..]
            )
        };
        text = slow(&text, "pprt_psq_load");
        text = slow(&text, "pprt_psq_store");
        text += &functions(&lay, play, wii);
        for single in [false, true] {
            let (load, store) = (name(false, single), name(true, single));
            text += &format!(
                "define i32 @test_{load}(ptr %m, i32 %a, i32 %r, i32 %g) {{
  %x = call i32 @{load}(ptr %m, i32 %a, i32 %r, i32 %g)
  ret i32 %x
}}
define i32 @test_{store}(ptr %m, i32 %a, i32 %r, i32 %g, i64 %t, i32 %pc) {{
  %x = call i32 @{store}(ptr %m, i32 %a, i32 %r, i32 %g, i64 %t, i32 %pc)
  ret i32 %x
}}
"
            );
        }
        text += super::super::EPILOGUE;
        static BUILDS: AtomicU32 = AtomicU32::new(0);
        let build = BUILDS.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("alchemii-psq-{}-{build}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (source, library) = (dir.join("psq.ll"), dir.join("psq.so"));
        std::fs::write(&source, text).unwrap();
        let output = std::process::Command::new(crate::clang::path())
            .args(["-O2", "-shared", "-fPIC", "-Wno-override-module", "-o"])
            .args([&library, &source])
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{errors}");
        let path = CString::new(library.to_str().unwrap()).unwrap();
        // SAFETY: the library was just built, and its functions have these signatures.
        unsafe {
            let library = dlopen(path.as_ptr(), 2);
            assert!(!library.is_null());
            let find = |store, single| {
                let name = CString::new(format!("test_{}", name(store, single))).unwrap();
                let found = dlsym(library, name.as_ptr());
                assert!(!found.is_null());
                found
            };
            let quick = Quick {
                load: [false, true]
                    .map(|s| std::mem::transmute::<*mut c_void, Load>(find(false, s))),
                store: [false, true]
                    .map(|s| std::mem::transmute::<*mut c_void, Save>(find(true, s))),
            };
            std::fs::remove_dir_all(&dir).unwrap();
            quick
        }
    }

    struct Random(u64);
    impl Random {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut x = self.0;
            x = (x ^ x >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ x >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
            x ^ x >> 31
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
        /// A double of any kind: a NaN, a limit, near a rounding edge, or a plain number.
        fn lane(&mut self) -> u64 {
            let sign = self.next() << 63;
            sign | match self.below(8) {
                0 => 0x7ff0_0000_0000_0000 | self.next() >> 12,
                1 => [0, 0x7ff0_0000_0000_0000, 1, 0x000f_ffff_ffff_ffff][self.below(4) as usize],
                2 => self.next() >> 1,
                3 => (f64::from(self.next() as u16) + 0.5).to_bits(),
                4 => (f64::from(self.next() as u8) - 0.001).to_bits(),
                5 => (870 + self.below(60)) << 52 | self.next() >> 12,
                6 => (self.below(300) as f64).to_bits(),
                _ => f64::from(f32::from_bits(self.next() as u32 & 0x7f7f_ffff)).to_bits(),
            }
        }
    }

    fn word(m: &Machine, offset: u32) -> u64 {
        let from = std::ptr::from_ref(m)
            .cast::<u8>()
            .wrapping_add(offset as usize);
        // SAFETY: the offset is of an eight-byte field of the machine.
        unsafe { from.cast::<u64>().read_unaligned() }
    }

    #[test]
    fn integer_loads_match_the_runtime() {
        let lay = region_abi::layout();
        for wii in [false, true] {
            let quick = quick(wii);
            let mut random = Random(1 + u64::from(wii));
            let machine = || {
                let profile = if wii { Profile::Wii } else { Profile::GameCube };
                let mut m = Machine::new(Config::new(profile), NullBus);
                m.cpu.msr = MSR_FP | MSR_DR;
                m.map_boot_memory();
                m.refresh_limits(u64::MAX);
                m
            };
            let (mut m, mut reference) = (machine(), machine());
            let mut places = vec![0x8000_0000u32, 0x8000_0400, 0x8123_4560, 0x817f_fffc];
            if wii {
                places.extend([0x9000_0000, 0x9000_0400, 0x9234_5678, 0x93ff_fffc]);
                places.extend([0x9000_0000 + lay.mem2_fast_len - 4]);
            }
            for &place in &places {
                let bytes: Vec<u8> = (0..16).map(|_| random.next() as u8).collect();
                let at = place & 0x1fff_ffff;
                for m in [&mut m, &mut reference] {
                    let _ =
                        m.write_physical(at, &bytes[..if at & 0xfff == 0xffc { 4 } else { 16 }]);
                }
            }
            places.extend([0xe000_0000, 0xcc00_8000, 0x7000_0000, 0x0000_1000]);
            // A map in which one line of each bank waits for a copy.
            let mut lines = vec![0u8; 0x2_0000];
            let marked = [0x40_0000u32, 0x1040_0000];
            for at in marked {
                let bank = if at >> 28 != 0 {
                    lay.mem1_copy_lines
                } else {
                    0
                };
                lines[(((at & 0x0fff_ffff) >> lay.copy_line_shift) + bank) as usize] = 1;
            }
            let own = word(&m, lay.copy_lines);
            assert_ne!(own, 0, "code reads the map without a test");
            places.extend(marked.map(|at| 0x8000_0000 + at));
            let mut taken = [0u32; 2];
            for _ in 0..200_000 {
                let (kind, scale) = (random.below(8) as u32, random.below(64) as u32);
                let (gqr, register) = (random.below(8) as u32, random.below(32) as u32);
                let single = random.below(2) as usize;
                let place = places[random.below(places.len() as u64) as usize];
                let address = place.wrapping_add(random.below(12) as u32).wrapping_sub(4)
                    | (random.below(4) as u32 / 3) << 30;
                let lanes = [random.lane(), random.lane()];
                for m in [&mut m, &mut reference] {
                    m.cpu.spr[912 + gqr as usize] =
                        (kind | scale << 8) << 16 | random.0 as u32 >> 16;
                    m.cpu.fpr[register as usize] = lanes;
                }
                let map = std::ptr::from_mut(&mut m)
                    .cast::<u8>()
                    .wrapping_add(lay.copy_lines as usize);
                // SAFETY: the field holds the address of a map, and only this call reads it.
                let done = unsafe {
                    map.cast::<u64>().write_unaligned(lines.as_ptr() as u64);
                    let done = quick.load[single](&mut m, address, register, gqr);
                    map.cast::<u64>().write_unaligned(own);
                    done
                };
                let what = format!("type {kind} scale {scale} single {single} at {address:#x}");
                let offset = address & 0x3fff_ffff;
                let bank2 = wii && offset >> 28 == 1;
                let inside = address >> 31 == 1
                    && address >> 29 != 7
                    && (offset < 0x017f_fffc
                        || bank2 && offset < 0x1000_0000 + lay.mem2_fast_len - 4);
                let line = offset & !0x3ff;
                let waits = marked.contains(&line) || offset & 0x3ff > 0x3fc;
                if done == SLOW {
                    assert!(kind < 4 || !inside || waits, "{what} took the slow way");
                    assert_eq!(m.cpu.fpr[register as usize], lanes, "{what}");
                    taken[0] += 1;
                    continue;
                }
                assert!(
                    kind >= 4 && !marked.contains(&line),
                    "{what} took the quick way"
                );
                let expected = pprt_psq_load(&mut reference, address, register, gqr, single as u32);
                assert_eq!(done, expected, "{what}");
                assert_eq!(m.cpu.fpr, reference.cpu.fpr, "{what}");
                taken[1] += 1;
            }
            assert!(taken[0] > 20_000 && taken[1] > 20_000, "{taken:?}");
        }
    }

    #[test]
    fn stores_match_the_runtime() {
        const PORT: u32 = 0xcc00_8000;
        struct Silent;
        impl Host for Silent {}
        let machine = || {
            let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
            m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, Silent);
            for (offset, value) in [(12, 0x8000), (16, 0x4_00e0), (20, 0x8000)] {
                let access = Access {
                    address: 0x0c00_3000 + offset,
                    width: 4,
                };
                m.store(Store { access, value }).unwrap();
            }
            m.map_boot_memory();
            m.write_spr(540, 0xcc00_0002).unwrap();
            m.write_spr(541, 0x0c00_002a).unwrap();
            m.cpu.msr = MSR_FP | MSR_DR;
            assert_eq!(m.run(0), Stop::Budget);
            m
        };
        let play = region_abi::play_layout();
        let quick = quick(false);
        let mut random = Random(3);
        let (mut m, mut reference) = (machine(), machine());
        // The buffer up to its length, the length, and the count of bytes.
        let gathered = |m: &Machine| {
            let by = word(m, play.gather);
            (by != 0).then(|| {
                let length = word(m, by as u32 + play.gather_len) as u8;
                let bytes: Vec<u8> = (0..u32::from(length))
                    .map(|n| word(m, by as u32 + n) as u8)
                    .collect();
                (bytes, word(m, word(m, play.gather_bytes) as u32))
            })
        };
        let mut taken = [0u32; 2];
        let places = [
            PORT,
            PORT,
            PORT,
            PORT,
            0x8000_9000,
            0xc000_9000,
            0xcc00_8020,
            0xe000_0000,
        ];
        for n in 0..200_000u64 {
            let kind = if random.below(4) == 0 {
                random.below(8) as u32
            } else {
                0
            };
            let (gqr, register) = (random.below(8) as u32, random.below(32) as u32);
            let single = random.below(2) as usize;
            let offset = [0, 0, 0, 4, 8, 24, 28, 2, 31][random.below(9) as usize];
            let address = places[random.below(places.len() as u64) as usize] + offset;
            let lanes = [random.lane(), random.lane()];
            for m in [&mut m, &mut reference] {
                m.cpu.spr[912 + gqr as usize] = kind | (random.0 as u32 & 0x3f) << 8;
                m.cpu.fpr[register as usize] = lanes;
            }
            let what = format!("store {n}: type {kind} single {single} at {address:#x}");
            let before = gathered(&m);
            let mut done = quick.store[single](&mut m, address, register, gqr, n, 0x8000_0100);
            taken[usize::from(done != SLOW)] += 1;
            if done == SLOW {
                assert_eq!(before, gathered(&m), "{what}");
                done = pprt_psq_store(
                    &mut m,
                    address,
                    register,
                    gqr,
                    single as u32,
                    n,
                    0x8000_0100,
                );
            }
            let expected = pprt_psq_store(
                &mut reference,
                address,
                register,
                gqr,
                single as u32,
                n,
                0x8000_0100,
            );
            assert_eq!(done, expected, "{what}");
            assert_eq!(gathered(&m), gathered(&reference), "{what}");
        }
        assert_eq!(
            m.ram(0, 0x5_0000).unwrap(),
            reference.ram(0, 0x5_0000).unwrap()
        );
        assert_eq!(m.cpu, reference.cpu);
        assert!(taken[0] > 20_000 && taken[1] > 20_000, "{taken:?}");
    }

    /// Stores to the locked cache while what allows them comes and goes.
    #[test]
    fn locked_cache_stores_match_the_runtime() {
        const LOCKED: u32 = 0xe000_0000;
        let machine = || {
            let mut m = Machine::new(Config::new(Profile::GameCube), NullBus);
            m.cpu.msr = MSR_FP | MSR_DR;
            m.map_boot_memory();
            m.write_spr(920, HID2_PSE | HID2_LCE).unwrap();
            assert_eq!(m.run(0), Stop::Budget);
            m
        };
        let quick = quick(false);
        let mut random = Random(4);
        let (mut m, mut reference) = (machine(), machine());
        let mut taken = [0u32; 2];
        let mut events = [0u32; 6];
        let mut direct_since = false;
        for n in 0..300_000u64 {
            if random.below(40) == 0 {
                let event = random.below(6) as usize;
                events[event] += u32::from(direct_since);
                direct_since = false;
                for m in [&mut m, &mut reference] {
                    match event {
                        0 => m.write_spr(920, HID2_PSE).unwrap(),
                        1 => m.write_spr(920, HID2_PSE | HID2_LCE).unwrap(),
                        // RAM in the place of the locked cache, or not.
                        2 => {
                            m.write_spr(540, LOCKED | 3).unwrap();
                            m.write_spr(541, 0x0020_0002).unwrap();
                        }
                        3 => m.write_spr(540, 0).unwrap(),
                        // Fails without translation, alike in both.
                        4 => drop(m.reserve(0x8000_0100)),
                        // Without translation until the next event of this kind.
                        _ => m.cpu.msr ^= MSR_DR,
                    }
                    if event == 5 || n % 3 == 0 {
                        assert_eq!(m.run(0), Stop::Budget);
                    }
                    if event == 1 {
                        let access = Access {
                            address: 0x8000_0100,
                            width: 4,
                        };
                        let _ = m.conditional_store(Store { access, value: 0 });
                    }
                }
            }
            let kind = [4, 5, 6, 7, 4, 6, 0, 3][random.below(8) as usize];
            let (gqr, register) = (random.below(8) as u32, random.below(32) as u32);
            let single = random.below(2) as usize;
            let offset = match random.below(8) {
                0 => 0x3ff8 + random.below(12) as u32,
                1 => (random.below(8) as u32).wrapping_sub(6),
                _ => random.below(0x4000) as u32,
            };
            let address = LOCKED.wrapping_add(offset);
            let lanes = [random.lane(), random.lane()];
            for m in [&mut m, &mut reference] {
                m.cpu.spr[912 + gqr as usize] = kind | (random.0 as u32 & 0x3f) << 8;
                m.cpu.fpr[register as usize] = lanes;
            }
            let what = format!("store {n}: type {kind} single {single} at {address:#x}");
            let mut done = quick.store[single](&mut m, address, register, gqr, n, 0x8000_0100);
            taken[usize::from(done != SLOW)] += 1;
            direct_since |= done != SLOW;
            if done == SLOW {
                let single = single as u32;
                done = pprt_psq_store(&mut m, address, register, gqr, single, n, 0x8000_0100);
            }
            let single = single as u32;
            let expected = pprt_psq_store(
                &mut reference,
                address,
                register,
                gqr,
                single,
                n,
                0x8000_0100,
            );
            assert_eq!(done, expected, "{what}");
            for at in address.wrapping_sub(2)..address.wrapping_add(6) {
                let access = Access {
                    address: at,
                    width: 1,
                };
                let (now, wanted) = (m.load(access), reference.load(access));
                assert_eq!(now.ok(), wanted.ok(), "{what}");
            }
            let shadow = 0x20_0000 + (offset & 0x1fff8);
            assert_eq!(
                m.ram(shadow, 16).unwrap(),
                reference.ram(shadow, 16).unwrap()
            );
        }
        assert_eq!(m.cpu, reference.cpu);
        assert!(taken[0] > 20_000 && taken[1] > 20_000, "{taken:?}");
        assert!(events.iter().all(|&n| n > 20), "{events:?}");
    }
}
