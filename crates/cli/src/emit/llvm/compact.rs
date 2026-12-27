//! The compact tier of Play v2 direct functions (spec 05c §5).
//!
//! A compact function is emitted by the same code as a full one, with the same entry, exits,
//! checks and helpers, so it computes what the full form computes. It differs only where the
//! full form spends code on speed:
//!
//! - Guest integer registers, CR, LR, CTR and XER stay in the machine: every read loads and
//!   every write stores, so no write-back or reload is emitted at exits, calls or aborts.
//!   Floating-point registers keep the full form's locals for reads, but every write also
//!   stores the register to the machine (a single pair through `play_compact_put_single`),
//!   so exits, calls and aborts write none back.
//! - Memory accesses are not grouped, and a scalar or float load or store calls one shared
//!   helper per width (`play_compact_load{w}`, `play_compact_store{w}`) that holds the full
//!   form's inline RAM path, pending-copy and watch tests, gather-port append and runtime
//!   call. The helper reads the fast-path mask and the DSP tracking flag from the machine,
//!   which holds what the full form's locals hold: an access that changes either one ends
//!   the function with a device exit. The site keeps what depends on it: the effective
//!   address, the alignment test, the register results and the abort on a miss or a device
//!   access.
//! - An abort names its block, the instructions completed and the device exit in one number;
//!   the shared abort path decodes it with the block's entry in the function's offsets
//!   table, which in a compact function also holds each block's length.
//! - Unwinds to dispatch and in-place service of a tail transfer call shared helpers.
//!
//! Functions are marked `minsize` and `noinline`.

use super::*;
use alchemii_runtime::region_abi::PlayUnwind;

/// Bits of a packed abort code: instructions completed (0..=64), then the device exit
/// (0, 1 or 3), then the block index (below 64).
const ABORT_DEVICE_SHIFT: u32 = 7;
const ABORT_BLOCK_SHIFT: u32 = 9;
/// What a helper answers for an access that completed but must end the function (a device
/// access): with 1 for an access that did nothing, the abort code is `abort_code(block,
/// offset, 0) - 1 + status`.
const EXIT_STATUS: u32 = 1 + (1 << ABORT_DEVICE_SHIFT) + 1;
/// Bits of a compact function's offsets table entry: block length, then the block's byte
/// offset.
const BLOCK_OFFSET_SHIFT: u32 = 7;

/// The attribute group of compact functions in a shard.
pub(super) const ATTRIBUTES: &str = "attributes #4 = { minsize noinline nounwind optsize }\n";

/// Declarations of the shared helpers, for every shard that may hold compact functions.
pub(super) const DECLARATIONS: &str =
    "declare hidden i64 @play_compact_load1(ptr, i32, i32, i32) #0
declare hidden i64 @play_compact_load2(ptr, i32, i32, i32) #0
declare hidden i64 @play_compact_load4(ptr, i32, i32, i32) #0
declare hidden i32 @play_compact_load8(ptr, i32, i32, i32, ptr) #0
declare hidden i32 @play_compact_store1(ptr, i32, i64, i32, i32, i32) #0
declare hidden i32 @play_compact_store2(ptr, i32, i64, i32, i32, i32) #0
declare hidden i32 @play_compact_store4(ptr, i32, i64, i32, i32, i32) #0
declare hidden i32 @play_compact_store8(ptr, i32, i64, i32, i32, i32) #0
declare hidden void @play_compact_unwind(ptr, i32, i32, i32, i32) #1
declare hidden i32 @play_compact_service(ptr, i32, i32, i32, i32, i32, i32) #1
declare hidden void @play_compact_abort(ptr, i32, i32, i32, i32, i32) #1
declare hidden i32 @play_compact_call(ptr, ptr, i32, i32, i32, i32) #0
declare hidden i32 @play_compact_lgpr1(ptr, i32, i32, i32, i32) #0
declare hidden i32 @play_compact_lgpr2(ptr, i32, i32, i32, i32) #0
declare hidden i32 @play_compact_lgpr4(ptr, i32, i32, i32, i32) #0
declare hidden i32 @play_compact_lgpr2s(ptr, i32, i32, i32, i32) #0
declare hidden i32 @play_compact_lgpr2r(ptr, i32, i32, i32, i32) #0
declare hidden i32 @play_compact_lgpr4r(ptr, i32, i32, i32, i32) #0
declare hidden i64 @play_compact_load4a(ptr, i32, i32, i32) #0
declare hidden i32 @play_compact_load8a(ptr, i32, i32, i32, ptr) #0
declare hidden i32 @play_compact_store4a(ptr, i32, i64, i32, i32, i32) #0
declare hidden i32 @play_compact_store8a(ptr, i32, i64, i32, i32, i32) #0
declare hidden void @play_compact_put_single(ptr, <2 x i32>) #0
declare hidden <2 x i64> @play_compact_widen_pair(<2 x i32>) #0
declare hidden i64 @play_compact_widen_single(i32) #0
declare hidden i32 @play_compact_narrow_single(i64) #0
declare hidden i32 @play_compact_quantized_single(i64) #0
";

/// The helpers of float transfers, which answer a miss (load) or a retry (store) for an
/// address that is not a multiple of 4, as `float_alignment` aborts in place.
const ALIGNED: &str = "define hidden i64 @play_compact_load4a(ptr noalias noundef nonnull %m, i32 %address, i32 %cd, i32 %cycles) #4 {
start:
  %low = and i32 %address, 3
  %bad = icmp ne i32 %low, 0
  br i1 %bad, label %miss, label %go
miss:
  ret i64 8589934592
go:
  %r = tail call i64 @play_compact_load4(ptr %m, i32 %address, i32 %cd, i32 %cycles)
  ret i64 %r
}

define hidden i32 @play_compact_load8a(ptr noalias noundef nonnull %m, i32 %address, i32 %cd, i32 %cycles, ptr noalias nonnull %out) #4 {
start:
  %low = and i32 %address, 3
  %bad = icmp ne i32 %low, 0
  br i1 %bad, label %miss, label %go
miss:
  ret i32 2
go:
  %r = tail call i32 @play_compact_load8(ptr %m, i32 %address, i32 %cd, i32 %cycles, ptr %out)
  ret i32 %r
}

define hidden i32 @play_compact_store4a(ptr noalias noundef nonnull %m, i32 %address, i64 %data, i32 %cd, i32 %cycles, i32 %pc) #4 {
start:
  %low = and i32 %address, 3
  %bad = icmp ne i32 %low, 0
  br i1 %bad, label %retry, label %go
retry:
  ret i32 1
go:
  %r = tail call i32 @play_compact_store4(ptr %m, i32 %address, i64 %data, i32 %cd, i32 %cycles, i32 %pc)
  ret i32 %r
}

define hidden i32 @play_compact_store8a(ptr noalias noundef nonnull %m, i32 %address, i64 %data, i32 %cd, i32 %cycles, i32 %pc) #4 {
start:
  %low = and i32 %address, 3
  %bad = icmp ne i32 %low, 0
  br i1 %bad, label %retry, label %go
retry:
  ret i32 1
go:
  %r = tail call i32 @play_compact_store8(ptr %m, i32 %address, i64 %data, i32 %cd, i32 %cycles, i32 %pc)
  ret i32 %r
}

";

/// The shared copies of the float format conversions, which a full function inlines.
const CONVERSIONS: &str = "define hidden <2 x i64> @play_compact_widen_pair(<2 x i32> %bits) #4 {
  %r = call <2 x i64> @widen_pair(<2 x i32> %bits)
  ret <2 x i64> %r
}

define hidden i64 @play_compact_widen_single(i32 %bits) #4 {
  %r = call i64 @widen_single(i32 %bits)
  ret i64 %r
}

define hidden i32 @play_compact_narrow_single(i64 %bits) #4 {
  %r = call i32 @narrow_single(i64 %bits)
  ret i32 %r
}

define hidden i32 @play_compact_quantized_single(i64 %bits) #4 {
  %r = call i32 @quantized_single(i64 %bits)
  ret i32 %r
}

";

/// A packed abort code (see `ABORT_BLOCK_SHIFT`).
fn abort_code(block: usize, completed: usize, device: u32) -> u32 {
    debug_assert!(completed < 1 << ABORT_DEVICE_SHIFT && device < 4 && block < 64);
    ((block as u32) << ABORT_BLOCK_SHIFT) | (device << ABORT_DEVICE_SHIFT) | completed as u32
}

/// A block's entry in its function's `@f{id}.offsets` table: its offset from the region
/// start, and in a compact function also its length for the shared abort path, packed as
/// `offset << BLOCK_OFFSET_SHIFT | length`, so the abort path needs no table of its own.
pub(super) fn block_word(block: &RegionBlock, compact: bool) -> u32 {
    if !compact {
        return block.offset;
    }
    debug_assert!(block.insns.len() < 1 << BLOCK_OFFSET_SHIFT);
    debug_assert!(block.offset < 1 << (32 - BLOCK_OFFSET_SHIFT));
    (block.offset << BLOCK_OFFSET_SHIFT) | block.insns.len() as u32
}

/// The offset in a `block_word` loaded as `word`.
pub(super) fn block_offset(f: &mut Func, word: &str, compact: bool) -> String {
    if compact {
        val!(f, "lshr i32 {word}, {BLOCK_OFFSET_SHIFT}")
    } else {
        word.to_owned()
    }
}

impl Func<'_> {
    /// The float format conversion `name` (`widen_pair`, `widen_single`, `narrow_single` or
    /// `quantized_single`): inline in a full function, the shared copy in a compact one.
    pub(super) fn conv(&self, name: &'static str) -> &'static str {
        if !self.compact {
            return name;
        }
        match name {
            "widen_pair" => "play_compact_widen_pair",
            "widen_single" => "play_compact_widen_single",
            "narrow_single" => "play_compact_narrow_single",
            "quantized_single" => "play_compact_quantized_single",
            _ => unreachable!("no shared copy of {name}"),
        }
    }

    /// `abort` in a compact function: one code for the shared abort path.
    pub(super) fn compact_abort(&mut self, cx: &Cx, completed: usize, device: u32) {
        let code = abort_code(cx.index, completed, device);
        self.set("i32", "abort_code", &code.to_string());
        self.br("abort");
    }

    /// `compact_abort` for a helper's answer `status`: 1 (the access did nothing) or
    /// `EXIT_STATUS` (it completed and the function must exit).
    fn compact_abort_status(&mut self, cx: &Cx, offset: usize, status: &str) {
        let base = abort_code(cx.index, offset, 0).wrapping_sub(1);
        let code = val!(self, "add i32 {status}, {}", c32(base));
        self.set("i32", "abort_code", &code);
        self.br("abort");
    }

    /// A direct call through `play_compact_call`, which holds the full form's guard, call,
    /// unwind test and continuation check (`play_check_continuation`). Returns the new
    /// countdown; an unwind has returned.
    pub(super) fn compact_call(
        &mut self,
        function: &str,
        cd: &str,
        target: &str,
        ret_pc: &str,
    ) -> String {
        let new_cd = val!(
            self,
            "call i32 @play_compact_call(ptr %m, ptr {function}, i32 {cd}, i32 {target}, i32 {ret_pc}, i32 %host_depth)"
        );
        let unwound = val!(self, "icmp eq i32 {new_cd}, -2147483648");
        let (leave, resume) = (self.label("pdc_unw"), self.label("pdc_ret"));
        self.br_if(&unwound, &leave, &resume, UNLIKELY);
        self.at(&leave);
        self.ret("-2147483648");
        self.at(&resume);
        new_cd
    }

    /// The depth bail of a compact function: `count_unwind(Depth)`, then the unwind to the
    /// entry block, through `play_compact_unwind`.
    pub(super) fn compact_bail(&mut self, blocks: usize) {
        let pc = if blocks == 1 {
            "%base_pc".to_owned()
        } else {
            let id = self.id;
            let index = val!(self, "zext i32 %entry to i64");
            let at = val!(
                self,
                "getelementptr inbounds [{blocks} x i32], ptr @f{id}.offsets, i64 0, i64 {index}"
            );
            let word = val!(self, "load i32, ptr {at}");
            let offset = block_offset(self, &word, true);
            val!(self, "add i32 %base_pc, {offset}")
        };
        ins!(
            self,
            "call void @play_compact_unwind(ptr %m, i32 %cd_in, i32 {pc}, i32 {}, i32 %host_depth)",
            PlayUnwind::Depth as u32
        );
        self.ret("-2147483648");
    }

    /// The shared abort path of a compact function, through `play_compact_abort`, which
    /// decodes the code and the aborting block's `block_word` into what the full form keeps
    /// in `abort_pc`, `abort_info` and `device_exit`, and counts and reports the abort as the
    /// full form does.
    pub(super) fn compact_abort_exit(&mut self, region: &CompiledRegion) {
        let cd = self.get("i32", "cd");
        let code = self.get("i32", "abort_code");
        let blocks = region.blocks.len();
        let word = if blocks == 1 {
            block_word(&region.blocks[0], true).to_string()
        } else {
            let id = self.id;
            let block = val!(self, "lshr i32 {code}, {ABORT_BLOCK_SHIFT}");
            let block = val!(self, "zext i32 {block} to i64");
            let at = val!(
                self,
                "getelementptr inbounds [{blocks} x i32], ptr @f{id}.offsets, i64 0, i64 {block}"
            );
            val!(self, "load i32, ptr {at}")
        };
        ins!(
            self,
            "call void @play_compact_abort(ptr %m, i32 {cd}, i32 {code}, i32 {word}, i32 %base_pc, i32 %host_depth)"
        );
        self.ret("-2147483648");
    }

    /// `count_unwind(cause)` and `play_direct_unwind_to_pc(cd, target)` through the shared
    /// helper.
    pub(super) fn compact_unwind(&mut self, cause: PlayUnwind, cd: &str, target: &str) {
        self.play_flush_all();
        ins!(
            self,
            "call void @play_compact_unwind(ptr %m, i32 {cd}, i32 {target}, i32 {}, i32 %host_depth)",
            cause as u32
        );
        self.ret("-2147483648");
    }

    /// `play_service_in_place` through the shared helper, which counts a refusal as `cause`.
    pub(super) fn compact_service(
        &mut self,
        cd: &str,
        pc: &str,
        cycles: i32,
        flags: u32,
        cause: PlayUnwind,
    ) {
        self.play_flush_all();
        let fresh = val!(
            self,
            "call i32 @play_compact_service(ptr %m, i32 {cd}, i32 {pc}, i32 {cycles}, i32 {}, i32 {}, i32 %host_depth)",
            c32(flags),
            cause as u32
        );
        let refused = val!(self, "icmp eq i32 {fresh}, -2147483648");
        let (leave, stay) = (self.label("psvc_stop"), self.label("psvc_stay"));
        self.br_if(&refused, &leave, &stay, UNLIKELY);
        self.at(&leave);
        self.ret("-2147483648");
        self.at(&stay);
        self.set("i32", "cd", &fresh);
        self.play_reload_mem_mask();
    }

    /// The helper suffix of a transfer: `a` for a float transfer, whose helper first tests
    /// the alignment the full form tests in place (`float_alignment`) and answers a miss.
    fn compact_suffix(&self, op: Transfer) -> &'static str {
        if !matches!(op.kind, TransferKind::Float(_) | TransferKind::FloatInteger) {
            return "";
        }
        "a"
    }

    /// A scalar or float load through `play_compact_load{width}`: 0 loaded, 1 loaded and
    /// the function must exit after the instruction, 2 nothing loaded.
    pub(super) fn compact_load(&mut self, cx: &Cx, op: Transfer, offset: usize, width: u8) {
        let address = self.address(op.address);
        let suffix = self.compact_suffix(op);
        let cycles = offset as u64 * self.cost;
        let cd = cx.time.clone();
        let integer = match op.kind {
            TransferKind::Unsigned(_) => Some(""),
            TransferKind::SignedHalf => Some("s"),
            TransferKind::Reverse(_) => Some("r"),
            _ => None,
        };
        if self.compact
            && let Some(kind) = integer
        {
            // Only compact regions keep the destination in the machine. A full
            // region must define its local and update the dirty set via play_loaded.
            let (_, _, slot) = self.slot(Reg::Gpr(op.register));
            let status = val!(
                self,
                "call i32 @play_compact_lgpr{width}{kind}(ptr %m, i32 {address}, i32 {cd}, i32 {cycles}, i32 {slot})"
            );
            self.compact_finish(cx, op, offset, &address, &status);
            return;
        }
        let (status, data) = if width == 8 {
            let status = val!(
                self,
                "call i32 @play_compact_load8{suffix}(ptr %m, i32 {address}, i32 {cd}, i32 {cycles}, ptr %scratch)"
            );
            (status, self.get("i64", "scratch"))
        } else {
            let result = val!(
                self,
                "call i64 @play_compact_load{width}{suffix}(ptr %m, i32 {address}, i32 {cd}, i32 {cycles})"
            );
            let status = val!(self, "lshr i64 {result}, 32");
            let status = val!(self, "trunc i64 {status} to i32");
            let data = val!(self, "and i64 {result}, 4294967295");
            (status, data)
        };
        let (missed, loaded) = (self.label("pcl_miss"), self.label("pcl_loaded"));
        let miss = val!(self, "icmp ugt i32 {status}, 1");
        self.br_if(&miss, &missed, &loaded, UNLIKELY);
        self.at(&missed);
        self.abort(cx, offset, false);
        self.at(&loaded);
        self.play_loaded(op, &data);
        self.update(op, &address);
        let (device, done) = (self.label("pcl_device"), self.label("pcl_done"));
        let is_device = self.nonzero(&status);
        self.br_if(&is_device, &device, &done, UNLIKELY);
        self.at(&device);
        self.abort(cx, offset + 1, true);
        self.at(&done);
    }

    /// The checks after an access whose helper answers 0, 1 or `EXIT_STATUS`, and the
    /// address update, which the full form makes after an access that completed.
    fn compact_finish(
        &mut self,
        cx: &Cx,
        op: Transfer,
        offset: usize,
        address: &str,
        status: &str,
    ) {
        if op.update {
            let (missed, completed) = (self.label("pca_miss"), self.label("pca_done"));
            let miss = val!(self, "icmp eq i32 {status}, 1");
            self.br_if(&miss, &missed, &completed, UNLIKELY);
            self.at(&missed);
            self.compact_abort(cx, offset, 0);
            self.at(&completed);
            self.update(op, address);
        }
        let (leave, done) = (self.label("pca_exit"), self.label("pca_next"));
        let failed = self.nonzero(status);
        self.br_if(&failed, &leave, &done, UNLIKELY);
        self.at(&leave);
        self.compact_abort_status(cx, offset, status);
        self.at(&done);
    }

    /// A scalar or float store through `play_compact_store{width}`: 0 stored, 1 nothing
    /// stored, `EXIT_STATUS` stored and the function must exit after the instruction.
    pub(super) fn compact_store(&mut self, cx: &Cx, op: Transfer, offset: usize, width: u8) {
        let address = self.address(op.address);
        let suffix = self.compact_suffix(op);
        let data = self.play_store_data(op);
        let cycles = offset as u64 * self.cost;
        let pc = self.pc(cx.off + 4 * offset as u32);
        let cd = cx.time.clone();
        let result = val!(
            self,
            "call i32 @play_compact_store{width}{suffix}(ptr %m, i32 {address}, i64 {data}, i32 {cd}, i32 {cycles}, i32 {pc})"
        );
        if self.compact {
            self.compact_finish(cx, op, offset, &address, &result);
        } else {
            // EXIT_STATUS and the inline FIFO status both take the completed
            // device-exit arm. Misses must leave the base register unchanged.
            self.store_result(cx, op, offset, &address, &result);
            self.update(op, &address);
        }
    }
}

/// A `Func` for printing a shared helper: no guest registers, no region.
fn helper_func<'a>(
    lay: &'a Layout,
    locals: &'a RegionLocals,
    cost: u64,
    wii: bool,
    play: PlayConfig,
) -> Func<'a> {
    Func {
        text: String::new(),
        next: 0,
        open: true,
        lay,
        locals,
        cost,
        wii,
        fast_float: true,
        play: Some(play),
        direct_play: true,
        compact: true,
        summaries: &[],
        fpr_plan: play::FprPlan::default(),
        has_device: false,
        id: 0,
        shard: 0,
        polls: Vec::new(),
        block: 0,
        idle_ram: None,
        idle_ram_checks: false,
        idle_leaf_until: None,
        pending: 0,
        through: false,
        precise: play_direct::Precise::default(),
        copy_loops: Vec::new(),
    }
}

/// The RAM pointers a helper reads from the machine, as direct functions do at entry.
fn helper_pointers(f: &mut Func<'_>) {
    let mem1 = f.mload("i64", f.lay.mem1);
    ins!(f, "%mem1 = inttoptr i64 {mem1} to ptr");
    let mem2 = f.mload("i64", f.lay.mem2);
    ins!(f, "%mem2 = inttoptr i64 {mem2} to ptr");
    f.play_load_pointers();
}

/// The access time the runtime path is given: `play_direct_access_time` for a block that
/// started with countdown `%cd`, `%cycles` into it.
fn helper_time(f: &mut Func<'_>) -> String {
    let slice_end = f.mload("i64", f.play_cfg().play_lay.slice_end);
    let cd = val!(f, "sext i32 %cd to i64");
    let base = val!(f, "sub i64 {slice_end}, {cd}");
    let cycles = val!(f, "zext i32 %cycles to i64");
    val!(f, "add i64 {base}, {cycles}")
}

/// The module of shared compact helpers: loads and stores of each width, unwinds and
/// in-place service.
pub(super) fn helpers(lay: &Layout, cost: u64, wii: bool, play: PlayConfig) -> String {
    let mut out = String::from(PRELUDE);
    out.push_str(play::prelude());
    out.push_str(paired::WIDEN_PAIR);
    out.push_str(play_direct::PRELUDE);
    let locals = RegionLocals {
        has_memory: true,
        ..RegionLocals::default()
    };
    for width in [1u8, 2, 4, 8] {
        let mut f = helper_func(lay, &locals, cost, wii, play);
        let wide = width == 8;
        if wide {
            writeln!(
                out,
                "define hidden i32 @play_compact_load8(ptr noalias noundef nonnull %m, i32 %address, i32 %cd, i32 %cycles, ptr noalias nonnull %out) #0 {{\nstart:"
            )
            .expect("writing to a String cannot fail");
        } else {
            writeln!(
                out,
                "define hidden i64 @play_compact_load{width}(ptr noalias noundef nonnull %m, i32 %address, i32 %cd, i32 %cycles) #0 {{\nstart:"
            )
            .expect("writing to a String cannot fail");
        }
        ins!(f, "%mem_mask = alloca i32");
        ins!(f, "%play_dsp_dirty = alloca i1");
        ins!(f, "%scratch = alloca i64");
        f.play_reload_mem_mask();
        helper_pointers(&mut f);
        let slow = f.label("pslow");
        let bits = u32::from(width) * 8;
        for (hit, base, ram_offset, _) in f.ram_paths("%address", width, false, &slow) {
            f.at(&hit);
            let pointer = f.guest_pointer(&base, &ram_offset);
            let raw = val!(f, "load i{bits}, ptr {pointer}, align 1, {TBAA_GUEST}");
            let raw = f.play_swap(width, &raw);
            if wide {
                ins!(f, "store i64 {raw}, ptr %out");
                f.ret("0");
            } else {
                let data = val!(f, "zext i{bits} {raw} to i64");
                ins!(f, "ret i64 {data}");
                f.open = false;
            }
        }
        f.at(&slow);
        let time = helper_time(&mut f);
        let scratch = if wide { "%out" } else { "%scratch" };
        let status = val!(
            f,
            "call i32 @pprt_load_slow(ptr %m, i32 %address, i32 {width}, i64 {time}, ptr {scratch})"
        );
        if wide {
            f.ret(&status);
        } else {
            let data = f.get("i64", "scratch");
            let data = val!(f, "and i64 {data}, 4294967295");
            let status = val!(f, "zext i32 {status} to i64");
            let status = val!(f, "shl i64 {status}, 32");
            let result = val!(f, "or i64 {status}, {data}");
            ins!(f, "ret i64 {result}");
        }
        out.push_str(&f.text);
        out.push_str("}\n\n");
    }
    for width in [1u8, 2, 4, 8] {
        let mut f = helper_func(lay, &locals, cost, wii, play);
        writeln!(
            out,
            "define hidden i32 @play_compact_store{width}(ptr noalias noundef nonnull %m, i32 %address, i64 %data, i32 %cd, i32 %cycles, i32 %pc) #0 {{\nstart:"
        )
        .expect("writing to a String cannot fail");
        ins!(f, "%mem_mask = alloca i32");
        ins!(f, "%play_dsp_dirty = alloca i1");
        f.play_reload_mem_mask();
        helper_pointers(&mut f);
        let (slow, done) = (f.label("pslow"), f.label("pdone"));
        let bits = u32::from(width) * 8;
        for (hit, base, ram_offset, mem2) in f.ram_paths("%address", width, true, &slow) {
            f.at(&hit);
            let pointer = f.guest_pointer(&base, &ram_offset);
            let narrow = if width == 8 {
                "%data".to_owned()
            } else {
                val!(f, "trunc i64 %data to i{bits}")
            };
            let raw = f.play_swap(width, &narrow);
            ins!(
                f,
                "store i{bits} {raw}, ptr {pointer}, align 1, {TBAA_GUEST}"
            );
            f.finish_ram_store(&ram_offset, width, &mem2, &done);
        }
        f.at(&slow);
        let runtime = f.label("pgather_slow");
        f.play_inline_gather("%address", "%data", width, &done, &runtime);
        f.at(&runtime);
        let time = helper_time(&mut f);
        let result = val!(
            f,
            "call i32 @pprt_store_slow(ptr %m, i32 %address, i64 %data, i64 {time}, i32 {width}, i32 %pc)"
        );
        // `RegionStore::FifoExit` (2) completed the store.
        let fifo = val!(f, "icmp eq i32 {result}, 2");
        let result = val!(f, "select i1 {fifo}, i32 {EXIT_STATUS}, i32 {result}");
        f.ret(&result);
        f.at(&done);
        f.ret("0");
        out.push_str(&f.text);
        out.push_str("}\n\n");
    }
    // Integer loads that also write the register: 0 loaded, 1 nothing loaded, `EXIT_STATUS`
    // loaded and the function must exit.
    for (width, kind) in [(1u8, ""), (2, ""), (4, ""), (2, "s"), (2, "r"), (4, "r")] {
        let mut f = helper_func(lay, &locals, cost, wii, play);
        writeln!(
            out,
            "define hidden i32 @play_compact_lgpr{width}{kind}(ptr noalias noundef nonnull %m, i32 %address, i32 %cd, i32 %cycles, i32 %slot) #4 {{\nstart:"
        )
        .expect("writing to a String cannot fail");
        let result = val!(
            f,
            "call i64 @play_compact_load{width}(ptr %m, i32 %address, i32 %cd, i32 %cycles)"
        );
        let status = val!(f, "lshr i64 {result}, 32");
        let status = val!(f, "trunc i64 {status} to i32");
        let (missed, loaded) = (f.label("miss"), f.label("loaded"));
        let miss = val!(f, "icmp ugt i32 {status}, 1");
        f.br_if(&miss, &missed, &loaded, "");
        f.at(&missed);
        f.ret("1");
        f.at(&loaded);
        // As `play_loaded`.
        let value = match kind {
            "s" => {
                let half = val!(f, "trunc i64 {result} to i16");
                val!(f, "sext i16 {half} to i32")
            }
            "r" if width == 2 => {
                let half = val!(f, "trunc i64 {result} to i16");
                let half = f.play_swap(2, &half);
                val!(f, "zext i16 {half} to i32")
            }
            "r" => {
                let word = val!(f, "trunc i64 {result} to i32");
                f.play_swap(4, &word)
            }
            _ => val!(f, "trunc i64 {result} to i32"),
        };
        let at = val!(f, "getelementptr inbounds i8, ptr %m, i32 %slot");
        ins!(f, "store i32 {value}, ptr {at}, {TBAA_MACHINE}");
        let code = val!(f, "mul i32 {status}, {EXIT_STATUS}");
        f.ret(&code);
        out.push_str(&f.text);
        out.push_str("}\n\n");
    }
    // The float transfers' variants: the alignment test, then the plain helper.
    out.push_str(ALIGNED);
    out.push_str(CONVERSIONS);
    // A single pair written through to the machine, widened as the full form's write-back
    // widens it.
    {
        let mut f = helper_func(lay, &locals, cost, wii, play);
        out.push_str(
            "define hidden void @play_compact_put_single(ptr noalias noundef nonnull %at, <2 x i32> %bits) #4 {\nstart:\n",
        );
        let pair = val!(f, "bitcast <2 x i32> %bits to <2 x float>");
        let wide = f.play_widen_pair(&pair);
        ins!(
            f,
            "store <2 x i64> {wide}, ptr %at, align 8, {TBAA_MACHINE}"
        );
        ins!(f, "ret void");
        out.push_str(&f.text);
        out.push_str("}\n\n");
    }
    let play_lay = play.play_lay;
    // `count_unwind` and `play_direct_unwind_to_pc` after the caller's write-back.
    writeln!(
        out,
        "define hidden void @play_compact_unwind(ptr noalias noundef nonnull %m, i32 %cd, i32 %pc, i32 %cause, i32 %host_depth) #1 {{
start:
  %base = getelementptr inbounds i8, ptr %m, i64 {}
  %cause64 = zext i32 %cause to i64
  %counter = getelementptr inbounds i64, ptr %base, i64 %cause64
  %count = load i64, ptr %counter, {TBAA_MACHINE}
  %nested = icmp ne i32 %host_depth, 0
  %nested64 = zext i1 %nested to i64
  %next = add i64 %count, %nested64
  store i64 %next, ptr %counter, {TBAA_MACHINE}
  call void @pprt_play_sync_exit(ptr %m, i32 %cd)
  %pc_at = getelementptr inbounds i8, ptr %m, i64 {}
  store i32 %pc, ptr %pc_at, {TBAA_MACHINE}
  ret void
}}
",
        play_lay.unwinds, lay.pc
    )
    .expect("writing to a String cannot fail");
    // A direct call: return to dispatch if the binding needs verification, call, and test
    // the continuation after a return as `play_check_continuation` does.
    writeln!(
        out,
        "define hidden i32 @play_compact_call(ptr noalias noundef nonnull %m, ptr %function, i32 %cd, i32 %target, i32 %ret_pc, i32 %host_depth) #0 {{
start:
  %check_at = getelementptr inbounds i8, ptr %m, i64 {check}
  %check = load i8, ptr %check_at, {TBAA_MACHINE}
  %direct = icmp eq i8 %check, 0
  br i1 %direct, label %call, label %guard, !prof !6
guard:
  call void @play_compact_unwind(ptr %m, i32 %cd, i32 %target, i32 {guard}, i32 %host_depth)
  ret i32 -2147483648
call:
  %next_depth = add i32 %host_depth, 1
  %new_cd = call i32 %function(ptr %m, i32 0, i32 %cd, i32 %target, i32 %ret_pc, i32 %next_depth)
  %unwound = icmp eq i32 %new_cd, -2147483648
  br i1 %unwound, label %unwind, label %returned, !prof !5
unwind:
  ret i32 -2147483648
returned:
  %stale_at = getelementptr inbounds i8, ptr %m, i64 {stale}
  %stale = load i32, ptr %stale_at, {TBAA_MACHINE}
  %check_after = load i8, ptr %check_at, {TBAA_MACHINE}
  %check32 = zext i8 %check_after to i32
  %either = or i32 %stale, %check32
  %ok = icmp eq i32 %either, 0
  br i1 %ok, label %resume, label %invalid, !prof !6
resume:
  ret i32 %new_cd
invalid:
  call void @play_compact_unwind(ptr %m, i32 %new_cd, i32 %ret_pc, i32 {invalidation}, i32 %host_depth)
  ret i32 -2147483648
}}
",
        check = lay.entry_check_needed,
        stale = play.play_lay.stale,
        guard = PlayUnwind::CallGuard as u32,
        invalidation = PlayUnwind::Invalidation as u32,
    )
    .expect("writing to a String cannot fail");
    // The abort path: the code decoded with the aborting block's offsets entry, the count of the
    // unwind as `BlockAbort` or `Device`, then `pprt_play_abort`.
    {
        let mut f = helper_func(lay, &locals, cost, wii, play);
        out.push_str(
            "define hidden void @play_compact_abort(ptr noalias noundef nonnull %m, i32 %cd, i32 %code, i32 %entry, i32 %base_pc, i32 %host_depth) #1 {\nstart:\n",
        );
        let offset = val!(f, "lshr i32 %entry, {BLOCK_OFFSET_SHIFT}");
        let pc = val!(f, "add i32 %base_pc, {offset}");
        let total = val!(f, "and i32 %entry, {}", (1 << BLOCK_OFFSET_SHIFT) - 1);
        let total = val!(f, "shl i32 {total}, 16");
        let completed = val!(f, "and i32 %code, {}", (1 << ABORT_DEVICE_SHIFT) - 1);
        let info = val!(f, "or i32 {total}, {completed}");
        let device = val!(f, "lshr i32 %code, {ABORT_DEVICE_SHIFT}");
        let device = val!(f, "and i32 {device}, 3");
        let is_device = val!(f, "icmp eq i32 {device}, 1");
        let kind = val!(
            f,
            "select i1 {is_device}, i64 {}, i64 {}",
            PlayUnwind::Device as u32,
            PlayUnwind::BlockAbort as u32
        );
        let base = f.mptr(play.play_lay.unwinds);
        let counter = val!(f, "getelementptr i64, ptr {base}, i64 {kind}");
        let count = val!(f, "load i64, ptr {counter}");
        let nested = val!(f, "icmp ne i32 %host_depth, 0");
        let nested = val!(f, "zext i1 {nested} to i64");
        let next = val!(f, "add i64 {count}, {nested}");
        ins!(f, "store i64 {next}, ptr {counter}");
        ins!(
            f,
            "call void @pprt_play_abort(ptr %m, i32 %cd, i64 0, i32 {pc}, i32 {info}, i32 {device})"
        );
        ins!(f, "ret void");
        out.push_str(&f.text);
        out.push_str("}\n\n");
    }
    // `play_service_in_place` after the caller's write-back: the fresh countdown, or the
    // unwind mark after counting a refusal as `cause`.
    writeln!(
        out,
        "define hidden i32 @play_compact_service(ptr noalias noundef nonnull %m, i32 %cd, i32 %pc, i32 %cycles, i32 %flags, i32 %cause, i32 %host_depth) #1 {{
start:
  %deadline_at = getelementptr inbounds i8, ptr %m, i64 {}
  %deadline = load i64, ptr %deadline_at, {TBAA_MACHINE}
  %fresh = call i32 @pprt_play_block_service(ptr %m, i32 %cd, i64 %deadline, i32 %pc, i32 %cycles, i32 %flags)
  %refused = icmp eq i32 %fresh, -2147483648
  br i1 %refused, label %counted, label %done
counted:
  %base = getelementptr inbounds i8, ptr %m, i64 {}
  %cause64 = zext i32 %cause to i64
  %counter = getelementptr inbounds i64, ptr %base, i64 %cause64
  %count = load i64, ptr %counter, {TBAA_MACHINE}
  %nested = icmp ne i32 %host_depth, 0
  %nested64 = zext i1 %nested to i64
  %next = add i64 %count, %nested64
  store i64 %next, ptr %counter, {TBAA_MACHINE}
  br label %done
done:
  ret i32 %fresh
}}
",
        play_lay.deadline, play_lay.unwinds
    )
    .expect("writing to a String cannot fail");
    out.push_str(EPILOGUE);
    out.push_str(ATTRIBUTES);
    out
}
