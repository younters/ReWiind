"""Compare heaps, locked caches, library locks and messages with a reference runner."""
import argparse
from pathlib import Path
import random
import sys

from check import ROOT, module
from program import DATA, Program, compare

M1, FG, M2, OVERLAY, CACHE = 0xF4000000, 0xE0000000, 0x10010000, 0xA0000000, 0xFFC40000
E1, E2 = 0xF6000000, 0x4E000000
ORIGINAL = 0x01000100
EXP, FRM = "MEMAllocFromExpHeapEx", "MEMAllocFromFrmHeapEx"
cases = []


def done(name, program, *ranges, limit=2_000_000, stop="returned"):
    cases.append((name, program.image(*ranges), limit, stop))


def fault(name, prepare, *call, stop="service_argument"):
    program = Program()
    prepare(program)
    program.call(*call)
    cases.append((name, program.image(), 100_000, stop))


def arenas():
    p = Program()
    for selector in (1, 2, 3):
        p.call("OSGetMemBound", selector, DATA, DATA + 4)
        p.peek(DATA), p.peek(DATA + 4)
        p.call("OSGetMemBound", selector, 0, 0)
    p.call("OSGetForegroundBucket", DATA, DATA + 4)
    p.peek(DATA), p.peek(DATA + 4)
    for at, size in [(0, 0), (0xFFFFFFFF, 2), (M1 - 1, 2), (E1 - 1, 2), (DATA + 0xFFFE, 4), (M1, E1 - M1), (E1, 1)]:
        p.call("OSIsAddressRangeDCValid", at, size)
        p.call("OSIsAddressValid", at)
    for at in range(E1 - 16, E1, 4):
        p.poke(at, 0x01020304)
    p.call("DCFlushRangeNoSync", E1 - 5, 5), p.call("DCZeroRange", E1 - 5, 4), p.call("DCZeroRange", 0xFFFFFFFF, 0)
    for name in ("OSCoherencyBarrier", "OSEnforceInorderIO", "OSMemoryBarrier"):
        p.call(name, 0x1234)
    p.call("OSIsEnabledOverlayArena"), p.call("OSIsAddressValid", OVERLAY)
    p.call("OSEnableOverlayArena", 1, DATA + 8, DATA + 12), p.poke(0xBBFFFFFC, 7)
    p.call("OSEnableOverlayArena", 0, 0, 0), p.call("OSIsEnabledOverlayArena"), p.call("OSIsAddressValid", 0xBC000000)
    p.call("OSDynLoad_GetLoaderHeapStatistics", DATA + 32)
    for selector in (0, 1, 2, 8):
        p.call("MEMGetBaseHeapHandle", selector)
    done("arenas", p, (E1 - 16, 16), (0xBBFFFFFC, 4), (DATA, 64), (M1, 80), (FG, 80), (M2, 112), (0x01400000, 12), (0x01400040, 12), (0x01410000, 8))
    fault("bound-output", lambda p: 0, "OSGetMemBound", 2, DATA, DATA + 1, stop="service_memory")
    fault("overlay-output", lambda p: 0, "OSEnableOverlayArena", 1, DATA, OVERLAY, stop="service_memory")
    fault("zero-edge", lambda p: 0, "DCZeroRange", E1 - 5, 6, stop="service_memory")
    fault("zero-table", lambda p: 0, "DCZeroRange", 0x01410000, 1, stop="service_memory")


def heaps(seed, flags):
    """Random work on nested heaps, checked against guest-visible lists and payloads."""
    r = random.Random(seed)
    p = Program()
    base = p.call("MEMAllocFromDefaultHeapEx", 0x9000, 64)
    exp = p.call("MEMCreateExpHeapEx", base, 0x4000, flags)
    frm = p.call("MEMCreateFrmHeapEx", base + 0x4000, 0x4000, flags)
    small = p.call("MEMCreateExpHeapEx", base + 0x8002, 0xFFD, flags)
    live = {exp.index: [], small.index: [], None: []}
    alignments = [4, 4, 8, 16, 32, 64, 256, -4, -8, -32, -64, -256, 1, 2, -1, 3, 0, 6, 0x20000]
    for _ in range(420):
        kind = r.random()
        heap = r.choice([exp, exp, small, None])
        blocks = live[heap.index if heap else None]
        size = r.choice([0, 1, 3, 4, 12, 20, 33, 64, 100, 250, 600, 1500]) if r.random() < .97 else r.choice([0x5000, 0xFFFFFFFF, 0xFFFFFFFC])
        align = r.choice(alignments)
        if kind < .5:
            if heap:
                blocks.append(p.call(EXP, heap, size, align))
            elif size < 0x5000 or size > 0x10000:
                blocks.append(p.call("MEMAllocFromDefaultHeapEx", size, align))
        elif kind < .8 and blocks:
            block = blocks.pop(r.randrange(len(blocks)))
            p.call("MEMFreeToExpHeap", heap, block) if heap else p.call("MEMFreeToDefaultHeap", block)
        elif kind < .88:
            p.call(FRM, frm, size, align)
        elif kind < .9:
            p.call("MEMFreeToFrmHeap", frm, r.randrange(4))
        elif kind < .93 and heap:
            p.call("MEMSetAllocModeForExpHeap", heap, r.randrange(3))
        elif kind < .96:
            p.call("MEMGetAllocatableSizeForExpHeapEx", heap or M2, align)
            p.call("MEMGetAllocatableSizeForFrmHeapEx", frm, align)
        else:
            p.call("MEMGetTotalFreeSizeForExpHeap", heap or M2)
            p.call("MEMDumpHeap", heap or M2)
    if seed % 2:
        p.call("MEMDestroyExpHeap", small), p.call("MEMDestroyFrmHeap", frm), p.call("MEMDestroyExpHeap", exp)
        p.call("MEMFreeToDefaultHeap", base)
    done(f"heaps-{seed}", p, (M2, 0x18000), (E2 - 0x4000, 0x4000), limit=5_000_000)


def limits():
    # A guest loop fills one heap to its allocation limit.
    code = [0x7FC802A6, 0x3FE00001, 0x3BA00000,  # mflr r30; lis r31,1; li r29,0
            0x38600004, 0x48000003 | ORIGINAL, 0x7FBD1A78, 0x37FFFFFF, 0x4082FFF0,
            0x38600004, 0x48000003 | ORIGINAL, 0x7FBD1A14,
            0x3C601001, 0x38800004, 0x38A00004, 0x48000003 | 0x01003118, 0x7FBD1A14,
            # Free one in the middle and take it back.
            0x3C60101D, 0x60630080, 0x48000003 | ORIGINAL + 8, 0x38600004, 0x48000003 | ORIGINAL, 0x7C63EA14,
            0x7FC803A6, 0x4E800020]
    cases.append(("limit", module(code), 2_000_000, "returned"))


def lifetime():
    p = Program()
    heap = p.call("MEMAllocFromDefaultHeap", 0x400)
    p.call("MEMCreateExpHeapEx", heap, 0x67, 0), p.call("MEMCreateExpHeapEx", heap, 0x6C, 0)
    p.call(EXP, heap, 0, 4), p.call(EXP, heap, 0, 4), p.call("MEMGetSizeForMBlockExpHeap", heap + 0x68)
    p.call("MEMCreateFrmHeapEx", heap, 0x6C, 0), p.call("MEMDestroyExpHeap", heap)
    p.call("MEMCreateFrmHeapEx", heap, 0x104, 2), p.call(FRM, heap, 9, -32), p.call(FRM, heap, 129, -32)
    p.call(FRM, heap, 0xFFFFFFFD, 3), p.call("MEMFreeToFrmHeap", heap, 0), p.call("MEMDestroyFrmHeap", heap)
    p.call("MEMCreateExpHeapEx", 0xFFFFFFF0, 0x100, 0), p.call("MEMCreateFrmHeapEx", M1, 0x1000, 0)
    p.call("MEMGetBaseHeapHandle", 1), p.call("MEMDestroyFrmHeap", M1), p.call("MEMGetBaseHeapHandle", 0)
    done("lifetime", p, (M2, 0x600), (M1, 96))

    def nested(p):
        at = p.call("MEMAllocFromDefaultHeap", 0x200)
        p.call("MEMCreateFrmHeapEx", at, 0x200, 0)
        return at

    program = Program()
    program.call("MEMFreeToDefaultHeap", nested(program))
    done("free-nested", program, stop="service_argument")
    program = Program()
    nested(program)
    program.call("MEMDestroyExpHeap", M2)
    done("destroy-nested", program, stop="service_argument")
    program = Program()
    at = program.call("MEMAllocFromDefaultHeap", 16)
    program.call("MEMFreeToDefaultHeap", at), program.call("MEMFreeToDefaultHeap", at)
    done("free-twice", program, stop="service_argument")
    names = [("MEMGetAllocatableSizeForExpHeapEx", 0x54), ("MEMFreeToExpHeap", 0x54), (EXP, 0x54), ("MEMDestroyExpHeap", 0x54),
             ("MEMSetAllocModeForExpHeap", 0x54), ("MEMFreeToFrmHeap", 0x4C), (FRM, 0x4C), ("MEMDumpHeap", 0x40)]
    for name, size in names:
        for i, handle in enumerate((0, M2 + 1, E1 - size + 4)):
            fault(f"handle-{name}-{i}", lambda p: 0, name, handle, 0, 4, stop="service_memory")
        fault(f"handle-{name}-kind", lambda p: 0, name, DATA + 0x100, 0, 4)
    fault("wrong-kind", lambda p: 0, FRM, M2, 16, 4)
    fault("frame-mode", lambda p: 0, "MEMFreeToFrmHeap", M1, 4)
    fault("size-owner", lambda p: 0, "MEMGetSizeForMBlockExpHeap", DATA)
    fault("destroyed-base", lambda p: p.call("MEMDestroyExpHeap", M2), "MEMAllocFromDefaultHeap", 4)
    fault("default-outputs", lambda p: 0, "CoreInitDefaultHeap", DATA, DATA + 4, DATA)


def allocators():
    record, table = DATA, DATA + 0x40
    p = Program()
    p.call("MEMInitAllocatorForExpHeap", record, M2, 256)
    p.call("MEMFreeToAllocator", record, p.call("MEMAllocFromAllocator", record, 31))
    p.poke(record, E1 - 4)
    p.call(0x01000114, record, p.call(0x01000110, record, 31))
    p.poke(record, table).poke(record + 8, -16).poke(table, 0x01000110)
    p.call("MEMFreeToDefaultHeap", p.call("MEMAllocFromAllocator", record, 7))
    # A guest replacement: the slot of OSGetCoreId ends the callback with 1.
    p.poke(table, 0x01001034).poke(table + 4, 0x01001034)
    p.call("MEMAllocFromAllocator", record, 7), p.call("MEMFreeToAllocator", record, 7)
    get, put = "OSDynLoad_GetAllocator", "OSDynLoad_SetAllocator"
    for args in [(DATA + 64, DATA + 68), (DATA, DATA), (0, DATA)]:
        p.call(get, *args)
    p.call(put, 0x01001034, 0x01001035), p.call(put, DATA, 0x01001034), p.call(0x01000118, 4, 0, 0)
    for size, alignment in [(-1, 4), (0, 4), (1, 0), (8, 3), (7, -3), (1, 6), (100, -64)]:
        p.call(0x01000118, size, alignment, DATA + 72)
        p.call(0x0100011C, p.peek(DATA + 72))
    p.poke(0x01400004, 0x01001034).poke(0x01400008, 0x01001038)
    p.call(0x01000118, 7, -1, DATA + 72), p.call(0x0100011C, 0x5000)
    p.call(put, 0x01001034, 0x01001038), p.call(get, DATA + 76, DATA + 80)
    done("allocators", p, (DATA, 96), (M2, 0x200))
    fault("allocator-table", lambda p: p.poke(record, E1 - 4), "MEMAllocFromAllocator", record, 1, stop="service_memory")
    for bad in (0, DATA, 0x01000111, E1):
        fault(f"allocator-target-{bad:x}", lambda p: p.poke(record, table).poke(table, bad), "MEMAllocFromAllocator", record, 1, stop="service_memory")
        fault(f"loader-target-{bad:x}", lambda p: p.poke(0x01400004, bad), 0x01000118, 4, 4, DATA)
    fault("statistics-edge", lambda p: 0, "OSDynLoad_GetLoaderHeapStatistics", E1 - 20, stop="service_memory")
    # Two nested guest allocators, stopped inside each callback and run to the end.
    code = [0x7FE802A6, 0x3C601000, 0x38800007, 0x49003117, 0x3CA01000, 0x80A5000C, 0x7C632A14, 0x7FE803A6, 0x4E800020,
            0x7FC802A6, 0x9083000C, 0x38630010, 0x38840001, 0x49003117, 0x7FC803A6, 0x4E800020,
            0x7FA802A6, 0x38600001, 0x49000103, 0x3CA01001, 0x7C651850, 0x7C632214, 0x7FA803A6, 0x4E800020]
    data = Program().put(0, DATA + 32, 0, 0, 0, DATA + 40, 0, 0, 0, 0x02000024, 0, 0x02000040, 0).data
    for limit, stop in [(5, "cycle_limit"), (11, "cycle_limit"), (27, "returned")]:
        cases.append((f"nested-{limit}", module(code, payload=bytes(data)), limit, stop))


def caches():
    p = Program(bytes(i * 7 + 1 & 255 for i in range(0x2000)))
    for size in (0, 0x4001, -1, 1, 0xE00):
        p.call("LCAlloc", size)
    p.call("LCGetUnallocated"), p.call("LCIsDMAEnabled"), p.call("LCEnableDMA"), p.call("LCEnableDMA"), p.call("LCDisableDMA")
    p.call("LCLoadDMABlocks", CACHE, DATA, 0), p.call("LCStoreDMABlocks", DATA + 0x2000, CACHE, 128)
    p.call("LCGetDMAQueueLength"), p.call("LCWaitDMAQueue", 0), p.call("LCDealloc", CACHE), p.call("LCAlloc", 512)
    p.call("MEMCreateFrmHeapEx", CACHE, 512, 5), p.call(FRM, CACHE, 40, 4), p.call("MEMDestroyFrmHeap", CACHE)
    p.call("LCDealloc", CACHE + 0x200), p.call("LCGetUnallocated"), p.call("LCDisableDMA"), p.call("LCDisableDMA"), p.call("LCIsDMAEnabled")
    thread = p.call("OSGetCurrentThread")
    p.call("OSSetThreadAffinity", thread, 7), p.call("LCEnableDMA"), p.call("OSSetThreadAffinity", thread, 2), p.call("LCEnableDMA")
    done("caches", p, (CACHE, 0x4000), (DATA + 0x2000, 0x1000))

    def ready(p):
        p.call("LCAlloc", 0x1000), p.call("LCEnableDMA")

    for i, args in enumerate([(CACHE, DATA, 129), (CACHE + 32, DATA, 128), (0xFFC00000, DATA, 1), (CACHE, 0xFFC80000, 1)]):
        fault(f"cache-{i}", ready, "LCLoadDMABlocks", *args)
    fault("cache-off", lambda p: p.call("LCAlloc", 512), "LCLoadDMABlocks", CACHE, DATA, 1)
    fault("cache-read", ready, "LCLoadDMABlocks", CACHE, DATA + 1, 0, stop="service_memory")
    fault("cache-write", ready, "LCStoreDMABlocks", DATA + 3, CACHE, 2, stop="service_memory")
    fault("cache-edge", ready, "LCLoadDMABlocks", CACHE, E1 - 32, 2, stop="service_memory")
    fault("cache-inside", ready, "LCDealloc", CACHE + 0x400)
    fault("cache-other", ready, "LCDealloc", 0xFFC80000)


def library():
    p = Program(b"private %n %s\0")
    p.peek(p.call("__gh_errno_ptr")), p.call("__gh_set_errno", -5)
    p.call("ENVGetEnvironmentVariable", DATA, DATA + 256, -1), p.call("ENVGetEnvironmentVariable", 0, -1, -1)
    p.call("OSReport", DATA, -1), p.call("OSVReport", DATA, -1), p.call("COSWarn", -1, DATA)
    for at in [0x01400900 + i * 16 for i in range(32)] + [0, 0x014008F0, 0x01400901, 0x01400B00, -1]:
        p.call("__ghs_flock_ptr", at)
    for name in ("__ghsLock", "__ghsUnlock"):
        p.call(name), p.call(name)
        p.call("__ghs_flock_file" if name == "__ghsLock" else "__ghs_funlock_file", 1)
    p.call("__ghs_flock_destroy", 1)
    for _ in range(100):
        p.call("__ghs_flock_create", DATA + 0x100), p.peek(DATA + 0x100)
    for i in range(1026):
        p.call("__ghs_mtx_init", DATA + 0x200 + 4 * i)
    p.call("__ghs_mtx_lock", DATA + 0x200), p.call("__ghs_mtx_lock", DATA + 0x200), p.call("__ghs_mtx_unlock", DATA + 0x200)
    p.call("__ghs_mtx_dst", DATA + 0x204), p.call("__ghs_mtx_dst", DATA + 0x204), p.call("__ghs_mtx_init", DATA + 0x1300)
    done("library", p, (0x01680000, 0xB000), (0x01410100, 128), (DATA, 0x1400), (0x01400400, 4))
    fault("panic", lambda p: p.poke(DATA, 0x61000000), "OSPanic", 0, 7, DATA, stop="guest_fatal")
    fault("panic-text", lambda p: 0, "OSPanic", DATA, 0, 0, stop="service_memory")
    fault("warn-edge", lambda p: p.poke(E1 - 4, -1), "COSWarn", 0, E1 - 4, stop="service_memory")
    fault("unlock-free", lambda p: 0, "__ghsUnlock")
    fault("stream-free", lambda p: 0, "__ghs_funlock_file", 1)
    fault("stream-index", lambda p: 0, "__ghs_flock_file", 100)
    fault("stream-closed", lambda p: 0, "__ghs_flock_file", 3)
    fault("stream-held", lambda p: p.call("__ghs_flock_file", 1), "__ghs_flock_destroy", 1)
    fault("mutex-held", lambda p: (p.call("__ghs_mtx_init", DATA), p.call("__ghs_mtx_lock", DATA)), "__ghs_mtx_dst", DATA)
    fault("mutex-owner", lambda p: (p.call("__ghs_mtx_init", DATA), p.poke(0x0168001C, -4).poke(0x01680020, 1)), "__ghs_mtx_lock", DATA)
    fault("mutex-pointer", lambda p: p.poke(DATA, 0x01680004), "__ghs_mtx_lock", DATA)
    fault("mutex-output", lambda p: 0, "__ghs_mtx_init", 1, stop="service_memory")
    # A worker takes a stream lock only after the main thread's last unlock.
    code = [0x7FE802A6, 0x38600001, 0x4900337F, 0x38600001, 0x4900337F, 0x38600002, 0x490031F3, 0x7C7E1B78, 0x3C800200,
            0x60840068, 0x38A00001, 0x38C00000, 0x490033B7, 0x49001097, 0x38600001, 0x49003387, 0x49001097, 0x38600001,
            0x49003387, 0x7FC3F378, 0x3C801000, 0x49003283, 0x3CA01000, 0x80650000, 0x7FE803A6, 0x4E800020,
            0x7FE802A6, 0x4900337F, 0x38600001, 0x49003387, 0x3860002A, 0x7FE803A6, 0x4E800020]
    for limit, stop in [(22, "cycle_limit"), (44, "returned")]:
        cases.append((f"stream-worker-{limit}", module(code), limit, stop))
    # The same with a pool mutex, whose record carries the wait queue. The worker exits while it holds the lock.
    p = Program()
    p.call("__ghs_mtx_init", DATA), p.call("__ghs_mtx_lock", DATA)
    worker = p.call("OSGetDefaultThread", 2)
    p.value(3, worker)
    start = len(p.code)
    p.code += [0, 0, 0x3CA01000, 0x38C00000, 0x48000003 | 0x010033B4]
    p.keep()
    p.call("OSYieldThread"), p.call("OSYieldThread"), p.call("__ghs_mtx_unlock", DATA)
    p.call("__ghs_mtx_lock", DATA), p.call("OSJoinThread", worker, DATA + 16), p.call("__ghs_mtx_unlock", DATA)
    image_length = len(p.code)
    entry = 0x02000000 + 4 * (image_length + 1)
    p.code[start:start + 2] = [0x3C800000 | entry >> 16, 0x60840000 | entry & 0xFFFF]
    p.code += [0x48000000 | 8 * 4, 0x7FE802A6, 0x7C7D1B78, 0x48000003 | 0x01003390, 0x3860002A, 0x7FE803A6, 0x4E800020, 0x60000000]
    done("mutex-worker", p, (0x01680000, 0x2C), (DATA, 32), limit=100_000)


def startup():
    # A preinitializer can replace an unused base heap, or leave handles that are refused.
    for name, words, stop in [
        ("keep", [(0x01400040, None)], "returned"),
        ("zero-default", [(0x01400048, 0)], "custom_heap"),
        ("bad-target", [(0x01400000, 0)], "custom_heap"),
        ("bad-handle", [(0x01400040, DATA + 1)], "custom_heap"),
        ("zero-mem1", [(0x01400040, 0)], "returned"),
    ]:
        p = Program()
        p.call("MEMGetBaseHeapHandle", 0), p.call("MEMGetBaseHeapHandle", 1)
        p.call("MEMAllocFromDefaultHeap", 24)
        q = Program()
        for at, value in words:
            if value is not None:
                q.poke(at, value)
        q.call("MEMCreateExpHeapEx", M1 + 0x1000, 0x1000, 5), q.call("MEMGetBaseHeapHandle", 0)
        main = p.code + p.digest((M2, 0x100), (M1, 0x100))
        before = q.code + [0x7FC803A6, 0x4E800020]
        cases.append((f"startup-{name}", module(main + before, payload=bytes(p.data), preinit=0x02000000 + 4 * len(main)), 100_000, stop))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--original", type=Path, required=True)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/wii-u")
    parser.add_argument("--only", default="")
    args = parser.parse_args()
    arenas(), limits(), lifetime(), allocators(), caches(), library(), startup()
    for seed in range(24):
        heaps(seed, (0, 1, 2, 5, 6, 4)[seed % 6])
    cases = [c for c in cases if args.only in c[0]]
    sys.exit(0 if compare(args.exe.resolve(), args.original.resolve(), cases) else 1)
