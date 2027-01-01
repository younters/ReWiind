"""Compare heaps, locked caches, library locks, process state and controllers with a reference runner."""
import argparse
from pathlib import Path
import random
import struct
import sys

from check import ROOT, module
from program import DATA, Program, compare

M1, FG, M2, OVERLAY, CACHE = 0xF4000000, 0xE0000000, 0x10010000, 0xA0000000, 0xFFC40000
E1, E2 = 0xF6000000, 0x4E000000
ORIGINAL = 0x01000100
EXP, FRM = "MEMAllocFromExpHeapEx", "MEMAllocFromFrmHeapEx"
cases = []


def done(name, program, *ranges, limit=2_000_000, stop="returned", script=()):
    cases.append((name, program.image(*ranges), limit, stop, [word for record in script for word in ("--vpad-state", record)]))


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


SAVE, THREAD, END = 0x010032B0, 0x01400100, E1
POLL, SUB, REGISTER, REGISTER_CORE = "ProcUIProcessMessages", "ProcUISubProcessMessages", "ProcUIRegisterCallback", "ProcUIRegisterCallbackCore"
IM, OUT = DATA + 0x100, DATA + 0x200


def words(p, at, *values):
    for i, value in enumerate(values):
        p.poke(at + 4 * i, value)


def identity():
    p = Program()
    p.call("OSGetUPID"), p.call("OSGetConsoleType"), p.call("OSGetSecurityLevel"), p.call("bspGetHardwareVersion", DATA)
    p.peek(DATA)
    p.call("MCP_Open"), p.call("IM_Open"), p.call("UCOpen")
    p.call("MCP_GetTitleId", 0x20001, DATA), p.call("MCP_GetTitleId", 0x10001, DATA + 16)
    p.call("MCP_GetSysProdSettings", 0x20001, DATA + 33), p.call("MCP_GetSysProdSettings", 0x10001, DATA + 33)
    for i in range(6):
        p.call("OSGetSharedData", i, i, OUT + 8 * i, OUT + 8 * i + 4), p.poke(OUT + 8 * i + 4, 0)
    # The font has button symbols now, so its size and content differ from the original's.
    p.call("OSIsAddressRangeDCValid", 0x01710000, 309000), p.call("OSIsAddressRangeDCValid", 0x01710000, 309409), p.call("OSIsAddressValid", 0x0170FFFF)
    for family, first in [("MCP_", 0x10001), ("IM_", 0x20001), ("UC", 0x30001)]:
        for _ in range(33):
            p.call(family + "Open")
        for handle in (first, first, first + 40, 0, 0x20001):
            p.call(family + "Close", handle)
        p.call(family + "Open"), p.call(family + "Open")
    done("identity", p, (DATA, 0x300))
    fault("title-alignment", lambda p: p.call("MCP_Open"), "MCP_GetTitleId", 0x10001, DATA + 4, stop="service_memory")
    fault("product-end", lambda p: 0, "MCP_GetSysProdSettings", 0, END - 69, stop="service_memory")
    fault("shared-same", lambda p: 0, "OSGetSharedData", 4, 0, DATA, DATA)
    fault("shared-output", lambda p: 0, "OSGetSharedData", 0, 0, DATA, 0x01710000, stop="service_memory")


def configuration():
    names = [b"cafe.language", b"cafe.apd_enable", b"cafe.cntry_reg", b"cafe.initial_launch", b"cafe.eula_agree", b"cafe.eula_version",
             b"cafe.time_zone", b"cafe.utc_offset", b"cafe.apd_period", b"cafe", b"other", b"cafe..x", b"cafe.", b"", b"cafe.z/", b"a" * 64, b"a" * 63]
    r = random.Random(1)
    p = Program()
    h = p.call("UCOpen")
    entries = [(name, kind, size, out) for name in names for kind, size, out in [(0, 4, 1), (0, 0, 0), (0, 3, 1), (3, 8, 1), (6, 4, 1), (0, 4, 0), (0, 0, 1)]]
    for i, (name, kind, size, out) in enumerate(entries):
        p.put(0x1001 + i * 0x54, name.ljust(64, b"\0"), 0x12345678, kind, 77, size, DATA + 0x5001 + 4 * i if out else 0)
    for i in range(len(entries)):
        p.call("UCReadSysConfig", h, 1, DATA + 0x1001 + i * 0x54)
    for _ in range(40):
        i = r.randrange(len(entries))
        p.call("UCReadSysConfig", h, r.randrange(1, len(entries) - i + 1), DATA + 0x1001 + i * 0x54)
    for count in (0, 257, -1):
        p.call("UCReadSysConfig", h, count, END)
    p.call("UCReadSysConfig", 0, 1, DATA + 0x1001)
    # Values may not overlap each other or the descriptors.
    for i, out in enumerate([DATA + 0x300, DATA + 0x303, DATA + 0x20, DATA + 0x150, DATA + 0x304]):
        p.put(i * 0x54, b"cafe.language".ljust(64, b"\0"), 0, 0, 0, 4, out)
    for i, count in [(0, 2), (2, 1), (2, 3), (3, 2), (0, 1)]:
        p.call("UCReadSysConfig", h, count, DATA + i * 0x54)
    done("configuration", p, (DATA, 0x6000))
    fault("configuration-value", lambda p: (p.call("UCOpen"), p.put(0, b"cafe.language".ljust(64, b"\0"), 0, 0, 0, 4, END)), "UCReadSysConfig", 0x30001, 1, DATA, stop="service_memory")
    fault("configuration-end", lambda p: 0, "UCReadSysConfig", 0, 1, END - 0x53, stop="service_memory")


def registers():
    r = random.Random(2)
    read, write, read16, write16 = "__OSReadRegister32Ex", "__OSWriteRegister32Ex", "OSReadRegister16", "OSWriteRegister16"
    p = Program()
    for bank in (6, 12):
        for value in (0xFFFFFFFE, 0x378080F8, 0xC0193101, 0x08420204, 0xFFFFFFFF, 0x80000000, 0x80000003, 0x40030205, 0xC0030204):
            p.call(write, bank, 13, value), p.call(read, bank, 13), p.call(read, bank, 14), p.call(write, bank, 14, value)
    for _ in range(1200):
        device = r.choice([0, 1, 2, 3, 3, 6, 6, 11, 12, 13, 14, 15])
        value = r.choice([r.getrandbits(32), r.randrange(70), 0, 0xFFFFFFFF])
        if device < 3:
            index = r.randrange(64) * 2 if device == 0 else r.randrange(32)
            p.call(read16, device, index), p.call(write16, device, index, value), p.call(read16, device, index)
            continue
        index = r.choice([0, 2, 3]) if device == 3 else r.randrange(15) if device in (6, 12) else r.randrange({11: 256, 13: 4, 14: 4, 15: 16}[device])
        p.call(read, device, index)
        if device not in (6, 12) or index > 11 or index % 3 == 0:
            p.call(write, device, index, value), p.call(read, device, index)
    done("registers", p)
    for i, (name, *args) in enumerate([
            (read16, 0, 1), (read16, 0, 128), (write16, 0, 0x1006C, 5), (read16, 1, 32), (write16, 2, 0x10000, 1), (read16, 3, 0), (read16, 6, 1),
            (read16, 15, 1), (read16, 16, 1), (read16, 4, 2), (read16, 10, 70000), (read, 0, 0), (read, 2, 125), (read, 3, 1), (write, 3, 4, 1), (read, 3, 0x10000),
            (read, 11, 256), (write, 13, 4, 9), (read, 14, 0x10004), (read, 15, 16), (read, 5, 0), (read, 0x10003, 2), (write, 6, 7, 0xC45D9D13),
            (write, 12, 1, 5), (read, 6, 15), (write, 6, 0x10000, 5)]):
        fault(f"register-{i}", lambda p: 0, name, *args)


def activity():
    p = Program()
    h = p.call("IM_Open")
    note = p.routine(lambda p: (p.call("IM_Close", h), p.call("OSGetCoreId")))
    for selector in range(12):
        p.call("IM_GetParameter", h, IM, selector, OUT, 0, 0), p.peek(OUT), p.peek(IM + 0xAC)
        p.call("IM_SetDeviceState", h, IM, selector, 0, 0) if selector != 4 else 0
    p.call("IMDisableDim"), p.call("IM_GetParameter", h, IM, 9, OUT, 0, 0), p.peek(OUT), p.call("IMEnableDim")
    p.call("IM_GetParameter", 5, IM, 1, OUT, 0, 0), p.call("IM_GetParameter", h, IM, 11, OUT, note, 5)
    old = p.call("OSDisableInterrupts")
    for i in range(3):
        p.call("IM_GetParameter", h, IM + 0x1000 + 0xB4 * i, 2 + i, OUT + 4 * i, note, 70 + i)
        p.call("IM_SetDeviceState", h, IM + 0x1000 + 0xB4 * i + 0x20, 1, note, 5)
    p.call("IM_GetParameter", h, IM + 0x2000, 1, IM + 0x1000, note, 5), p.call("IM_Close", h)
    p.peek(OUT)
    p.call("OSRestoreInterrupts", old), p.peek(OUT), p.call("IM_Close", h), p.call("IMGetTimeBeforeAPD", OUT), p.peek(OUT)
    p.call("IMIsAPDEnabledBySysSettings", OUT), p.peek(OUT)
    done("activity", p, (DATA, 0x3000))

    p = Program()
    p.call("IM_Open"), p.call("OSDisableInterrupts")
    note = p.routine()
    for i in range(66):
        p.call("IM_SetDeviceState", 0x20001, IM + 0xB4 * i, 0, note, i)
    p.call("OSRestoreInterrupts", 1), p.call("OSGetUPID")
    done("activity-limit", p, (DATA, 0x3000))

    # A released request is forgotten.
    p = Program()
    p.call("IM_Open"), p.call("OSDisableInterrupts")
    note = p.routine()
    block = p.call("MEMAllocFromDefaultHeapEx", 0x200, 64)
    p.call("IM_SetDeviceState", 0x20001, block, 0, note, 1), p.call("IM_SetDeviceState", 0x20001, IM, 0, note, 2)
    p.call("MEMFreeToDefaultHeap", block), p.call("OSRestoreInterrupts", 1), p.call("OSGetUPID")
    done("activity-free", p)

    ticks = 62_156_250
    for name, state, seconds in [("idle", 1, 3600), ("early", 1, 3599), ("held", 2, 5000), ("reset", 0, 3599)]:
        p = Program()
        p.call("IM_Open"), p.call("ProcUIInit", SAVE)
        if state == 0:
            p.call("OSSleepTicks", 0, ticks)
        p.call("IM_SetDeviceState", 0x20001, IM, state, 0, 0)
        for part in (seconds - 40, 40):
            p.call("OSSleepTicks", part * ticks >> 32, part * ticks)
            p.call("IMGetTimeBeforeAPD", OUT), p.peek(OUT), p.call("IM_GetParameter", 0x20001, IM, 8, OUT, 0, 0), p.peek(OUT)
            p.call("IM_GetParameter", 0x20001, IM, 0, OUT, 0, 0), p.peek(OUT), p.call("OSGetShutdownReason")
        p.call(POLL, 0), p.call("SYSLaunchSettings", 0), p.call("OSGetShutdownReason")
        done(f"activity-{name}", p, limit=1 << 44)
    fault("request-overlap", lambda p: 0, "IM_GetParameter", 0, IM, 0, IM + 0xB0, 0, 0)
    fault("request-target", lambda p: 0, "IM_GetParameter", 0, IM, 0, OUT, 0x0100000C, 0)
    fault("request-memory", lambda p: 0, "IM_SetDeviceState", 0, 0x01710000, 0, 0, 0, stop="service_memory")


def foreground():
    # Release and return with announcements on every core, a driver of the program and nested polls.
    p = Program()
    p.put(0x400, b"alpha\0\0\0beta\0")
    inner = lambda p: (p.call(POLL, 1), p.call(SUB, 1), p.call("ProcUIInForeground"), p.call("OSGetCoreId"), p.call("OSIsMainCore"),
                       p.call("OSGetForegroundBucket", OUT, OUT + 4), p.peek(OUT))
    name, other = p.routine(result=DATA + 0x400, tag=1), p.routine(result=DATA + 0x408, tag=2)
    started, notice, save = p.routine(inner, tag=3), p.routine(inner, tag=4), p.routine(lambda p: (inner(p), p.call("OSSavesDone_ReadyToRelease")), tag=5)
    remove = p.routine(lambda p: (p.call(REGISTER, 1, 0, 3, 0), p.call("OSSavesDone_ReadyToRelease")), tag=6)
    words(p, DATA + 0x500, name, started, notice, notice, notice), words(p, DATA + 0x520, other, 0, notice, notice, notice)
    driver = "OSDriver_Register"
    p.call(driver, 0, 5, DATA + 0x500, 11, OUT + 16, OUT + 20, OUT + 24), p.call(driver, 1, 5, DATA + 0x500, 11, 0, 0, 0)
    p.call(driver, 1, 5, DATA + 0x500, 12, 0, 0, 0), p.call(driver, 1, 1, DATA + 0x520, 13, 0, 0, OUT + 28)
    p.call(driver, 2, 5, DATA + 0x500, 14, 0, 0, 0), p.call(driver, 1, 5, DATA + 0x520, 14, OUT, OUT, 0)
    p.call("ProcUIShutdown"), p.call("_SYSSwitchTo", 5)
    p.call("ProcUIInitEx", save, 0xFEDCBA98), p.call("ProcUIInitEx", save, 0xFEDCBA98)
    for kind in range(6):
        for core, priority, context in [(2, 5, 1), (0, 1, 2), (1, 5, 3)]:
            p.call(REGISTER_CORE, kind, remove if kind == 1 and core == 0 else notice, context + 16 * kind, priority, core)
    p.call(REGISTER, 1, notice, 3, 9)
    p.call("OSIsHomeButtonMenuEnabled"), p.call("OSEnableHomeButtonMenu", 0), p.call("OSEnableHomeButtonMenu", 2)
    p.call("OSSetScreenCapturePermission", 0), p.call("OSSetScreenCapturePermission", 7), p.call("OSSetScreenCapturePermission", 1)
    h = p.call("IM_Open")
    for home in (0, 1, 1):
        p.call("OSEnableHomeButtonMenu", home)
        p.call("IM_SetDeviceState", h, IM, 3, 0, 0), p.call(SUB, 1)
        for block in (0, 0):
            p.call(POLL, block)
        if home:
            p.call("ProcUIDrawDoneRelease"), p.call("_SYSSwitchTo", 5)
        for block in (0, 0, 0):
            p.call(POLL, block), p.call("ProcUIInForeground"), p.call("OSGetForegroundBucket", OUT, OUT + 4)
        p.call("_SYSDirectlySwitchTo", 5), p.call(POLL, 1), p.call("ProcUIDrawDoneRelease") if home else 0, p.call(POLL, 1)
    p.call("SYSLaunchMenu", 5), p.call("OSGetShutdownReason"), p.call(SUB, 1), p.call(POLL, 1), p.call(POLL, 1), p.call("ProcUIInForeground")
    p.call(driver, 1, 5, DATA + 0x500, 30, 0, 0, 0), p.call("ProcUIShutdown")
    done("foreground", p, (DATA, 0x600))

    # The thread inside an announcement ends. Another one completes the request.
    for depth in range(3):
        p = Program()
        ending = p.routine(lambda p: p.call("OSExitThread", 7), tag=1)
        worker = p.routine(lambda p: (p.call(POLL, 1), p.call("OSExitThread", 8)), tag=2)
        save = ending if depth == 1 else SAVE
        p.call("ProcUIInit", save)
        for kind, core in [(1, 2), (4, 0)]:
            p.call(REGISTER_CORE, kind, ending if depth == 2 * (kind == 4) else p.routine(tag=3), kind, 0, core)
        p.call("_SYSSwitchTo", 5)
        def work(p):
            p.call("OSCreateThread", DATA + 0x1000, worker, 0, 0, DATA + 0x4000, 0x2000, 30, 2), p.call("OSResumeThread", DATA + 0x1000)
            p.call("OSJoinThread", DATA + 0x1000, OUT), p.peek(OUT), p.call(SUB, 0)
        work(p), p.call(POLL, 1)
        p.call("OSSavesDone_ReadyToRelease"), p.call("ProcUIDrawDoneRelease")
        work(p), p.call(POLL, 0), p.call(POLL, 0), p.call(POLL, 1)
        done(f"foreground-exit-{depth}", p)

    p = Program()
    p.put(0x400, b"\0")
    name = p.routine(lambda p: p.call("OSBlockSet", DATA + 0x400, 65, 1), result=DATA + 0x400)
    words(p, DATA + 0x500, name, 0, 0, 0, 0)
    for i in range(66):
        p.poke(DATA + 0x400, 0), p.put(0x3000 + 8 * i, b"n%d\0" % i)
    long, empty = p.routine(result=DATA + 0x600), p.routine(result=DATA + 0x700)
    p.put(0x600, b"x" * 64)
    words(p, DATA + 0x520, long, 0, 0, 0, 0), words(p, DATA + 0x540, empty, 0, 0, 0, 0)
    for i, at in [(1, 0x520), (2, 0x540), (3, 0x500), (4, 0x500)]:
        p.call("OSDriver_Register", 0, 0, DATA + at, i, OUT, 0, 0), p.peek(OUT)
    table = p.routine(lambda p: 0, result=DATA + 0x3000)
    p.poke(DATA + 0x500, table)
    for i in range(66):
        words(p, DATA + 0x3000, 0x6E000000 + i * 256)
        p.call("OSDriver_Register", 0, i % 5, DATA + 0x500, 100 + i, 0, OUT, 0)
    done("driver-limit", p)

    for name, prepare, call in [
            ("poll-uninitialized", lambda p: 0, (POLL, 1)), ("draw-uninitialized", lambda p: 0, ("ProcUIDrawDoneRelease",)),
            ("init-slot", lambda p: 0, ("ProcUIInit", 0x0100000C)), ("init-other", lambda p: p.call("ProcUIInitEx", SAVE, 1), ("ProcUIInit", SAVE)),
            ("draw-foreground", lambda p: p.call("ProcUIInit", SAVE), ("ProcUIDrawDoneRelease",)),
            ("register-kind", lambda p: p.call("ProcUIInit", SAVE), (REGISTER, 6, SAVE, 0, 0)), ("register-core", lambda p: p.call("ProcUIInit", SAVE), (REGISTER_CORE, 1, SAVE, 0, 0, 3)),
            ("register-target", lambda p: p.call("ProcUIInit", SAVE), (REGISTER, 1, DATA, 0, 0)),
            ("register-many", lambda p: (p.call("ProcUIInit", SAVE), [p.call(REGISTER, 1, SAVE, 1, i) for i in range(256)], p.call(REGISTER_CORE, 1, 0, 1, 0, 2)), (REGISTER, 1, SAVE, 1, 0)),
            ("shutdown-releasing", lambda p: (p.call("ProcUIInit", SAVE), p.call("_SYSSwitchTo", 5), p.call(POLL, 1)), ("ProcUIShutdown",)),
            ("flip-background", lambda p: (p.call("ProcUIInit", SAVE), p.call("_SYSSwitchTo", 5), p.call(POLL, 1), p.call("ProcUIDrawDoneRelease"), p.call(POLL, 0)), ("OSScreenFlipBuffersEx", 0)),
            ("init-inside", lambda p: (p.call("ProcUIInit", p.routine(lambda p: p.call("ProcUIInit", SAVE))), p.call("_SYSSwitchTo", 5)), (POLL, 1))]:
        fault(name, prepare, *call)
    fault("driver-output", lambda p: p.put(0, SAVE), "OSDriver_Register", 0, 0, DATA, 1, 0, 0, END, stop="service_memory")
    fault("driver-name", lambda p: words(p, DATA, p.routine(result=END), 0, 0, 0, 0), "OSDriver_Register", 0, 0, DATA, 1, 0, 0, 0, stop="service_memory")


def random_foreground(seed):
    """Random calls on the foreground state. Some end in a fault, which must match too."""
    r = random.Random(seed)
    p = Program()
    p.put(0x400, b"alpha\0\0\0")
    nested = [lambda p: p.call(POLL, 1), lambda p: p.call("OSSavesDone_ReadyToRelease"), lambda p: p.call("ProcUIInForeground"),
              lambda p: p.call(REGISTER, r.randrange(6), 0, r.randrange(3), 0), lambda p: p.call("_SYSSwitchTo", 5), lambda p: p.call("OSGetCoreId")]
    spots = [p.routine(lambda p: [r.choice(nested)(p) for _ in range(r.randrange(4))], result=DATA + 0x400, tag=i) for i in range(6)] + [SAVE]
    words(p, DATA + 0x500, spots[0], r.choice([0, spots[1]]), spots[2], spots[3], spots[4])
    save = r.choice([SAVE, SAVE, spots[5]])
    p.call("ProcUIInitEx", save, 9), p.call("IM_Open")
    steps = [lambda: p.call(POLL, r.randrange(2))] * 8 + [lambda: p.call(SUB, 1), lambda: p.call("OSSavesDone_ReadyToRelease")] + [
        lambda: p.call(REGISTER_CORE, r.randrange(6), r.choice(spots), r.randrange(3), r.randrange(4), r.randrange(3))] * 4 + [
        lambda: p.call("_SYSSwitchTo", 5), lambda: p.call("IM_SetDeviceState", 0x20001, IM, 3, 0, 0), lambda: p.call("OSEnableHomeButtonMenu", r.randrange(4)),
        lambda: p.call("OSDriver_Register", r.randrange(2), r.randrange(4), DATA + 0x500, r.randrange(8), 0, 0, 0), lambda: p.call(REGISTER, r.randrange(6), 0, r.randrange(3), 0)]
    rare = [lambda: p.call("ProcUIDrawDoneRelease")] * 6 + [lambda: p.call("SYSLaunchMenu"), lambda: p.call("ProcUIShutdown")]
    for _ in range(150):
        r.choice(steps)()
        if r.random() < .03:
            p.call("_SYSSwitchTo", 5), p.call("OSEnableHomeButtonMenu", 1), p.call("_SYSSwitchTo", 5), p.call(POLL, 0), p.call(POLL, 0), p.call("OSSavesDone_ReadyToRelease"), r.choice(rare)(), p.call(POLL, 1)
    done(f"foreground-random-{seed}", p, (DATA, 0x600), stop=None)


def arguments():
    LIST, BLOCK, DESC = 0x01580000, 0x01588000, 0x0158FF00
    names = [b"anchor", b"result", b"url", b"miv_data", b"join_pid", b"other", b""]
    p = Program()
    for i, name in enumerate(names):
        p.put(0x40 * i, name + b"\0")
    p.put(0x200, b"text\0\1\2\3"), p.put(0x240, 0, 0, 0, 7)
    see = p.routine(lambda p: (p.call("_SYSDeserializeStandardArg", DESC, OUT + 0x100), p.peek(DESC), p.peek(DESC + 4), p.peek(DESC + 8),
                               p.call("SYSDeserializeSysArgs", 0, 0), p.call("SYSSerializeSysArgs", END, END, 1), p.call("SYSGetStandardArgs", OUT + 0x120)))
    get = lambda: (p.call("SYSGetStandardArgs", OUT + 0x140), [p.peek(OUT + 0x140 + 4 * i) for i in range(4)],
                   words(p, DATA + 0x800, 200, 9, 9, 9, 101, 9, 9, 9, 101, 9, 9, 9, 400, 9, 9, 9, 300, 9, 9, 9, 999, 9, 9, 9, 100, 9, 9, 9, 0),
                   p.call("SYSGetArguments", DATA + 0x800, DATA + 0x900), [p.peek(DATA + 0x800 + 4 * i) for i in range(28)], p.peek(DATA + 0x900))
    get(), p.call("SYSGetArguments", 0, 0), p.call("SYSGetArguments", 0, DATA + 0x900), p.call("SYSDeserializeSysArgs", see, 1)
    for name in range(7):
        for data, size in [(0x200, 5), (0x200, 8), (0x240, 4), (0x200, 0), (0x200, 1025), (0x1000, 4097), (0x1000, 0x7F01), (0x23C, 4)]:
            p.call("SYSSerializeSysArgs", DATA + 0x40 * name, DATA + data, size)
            p.call("SYSSerializeSysArgsToBuffer", DATA + 0xA01, DATA + 0xA00 - 4, 24, DATA + 0x40 * name, DATA + data, size), p.peek(DATA + 0xA00 - 4), p.peek(DATA + 0xA0D)
            p.call("SYSDeserializeSysArgsFromBlock", DATA + 0xA01, 24, see, name), p.call("SYSDeserializeSysArgsFromBlock", DATA + 0xA01, 20, see, name)
    words(p, DATA + 0x300, DATA + 0x200, 5), p.call("_SYSSerializeStandardArgsIn", DATA + 0x300), p.poke(DATA + 0x304, 0), p.call("_SYSSerializeStandardArgsIn", DATA + 0x300)
    get(), p.call("SYSDeserializeSysArgs", see, 0x51)
    p.call("SYSClearSysArgs"), p.call("SYSClearSysArgs"), get()
    for _ in range(66):
        p.call("SYSSerializeSysArgs", DATA + 0x40, END, 0)
    p.call("SYSClearSysArgs"), p.call("SYSSerializeSysArgs", DATA + 0x40, DATA, 0x7EF0), p.call("SYSSerializeSysArgs", DATA + 0x40, END, 0)
    p.call("OSIsAddressValid", LIST + 0x7EFF), p.call("OSIsAddressValid", LIST + 0x7F00), p.call("OSIsAddressValid", DESC)
    p.call("SYSDeserializeSysArgsFromBlock", END, 0, see, 0), p.call("OSIsAddressValid", BLOCK)
    done("arguments", p, (DATA, 0x1000))

    # Damaged blocks.
    p = Program()
    good = bytes([0, 0, 0, 2, 0, 0, 0, 3]) + b"x\0\0\0\xaa\xbb\xcc\0" + bytes([0, 0, 0, 7, 0, 0, 0, 2]) + b"anchor\0\0a\0\0\0"
    see = p.routine()
    r = random.Random(4)
    for i in range(80):
        bad = bytearray(good)
        if i:
            bad[r.randrange(len(bad))] = r.choice([0, 1, 7, 8, 255])
        p.put(0x1000 + 64 * i, bytes(bad))
        p.call("SYSDeserializeSysArgsFromBlock", DATA + 0x1000 + 64 * i, r.choice([36, 36, 36, 16, 35, 40]), see, i), p.call("OSIsAddressValid", BLOCK + 20)
    done("arguments-blocks", p)
    p = Program()
    ending = p.routine(lambda p: p.call("OSExitThread", 7))
    worker = p.routine(lambda p: p.call("SYSDeserializeSysArgs", ending, 1))
    p.put(0, b"result\0"), p.call("SYSSerializeSysArgs", DATA, DATA, 8)
    p.call("OSCreateThread", DATA + 0x1000, worker, 0, 0, DATA + 0x4000, 0x2000, 30, 2), p.call("OSResumeThread", DATA + 0x1000)
    p.call("OSJoinThread", DATA + 0x1000, OUT), p.call("OSIsAddressValid", DESC), p.call("SYSDeserializeSysArgs", p.routine(), 2), p.call("SYSClearSysArgs")
    done("arguments-exit", p)

    key = lambda p: p.put(0, b"x\0")
    for i, (stop, call) in enumerate([
            ("service_memory", ("SYSSerializeSysArgsToBuffer", END, END, 16, END, END, 3)), ("service_memory", ("SYSSerializeSysArgsToBuffer", END, DATA + 64, 16, END, END, 3)),
            ("service_memory", ("SYSSerializeSysArgsToBuffer", END, DATA + 64, 16, DATA, END, 3)), ("service_memory", ("SYSSerializeSysArgsToBuffer", END, DATA + 64, 15, DATA, END, 3)),
            ("service_argument", ("SYSSerializeSysArgsToBuffer", DATA + 0x800, DATA + 0x80C, 16, DATA, DATA, 3)), ("service_memory", ("SYSSerializeSysArgs", DATA, END, 1)),
            ("service_argument", ("SYSDeserializeSysArgs", 0, 0)), ("service_argument", ("SYSDeserializeSysArgsFromBlock", 0, 0, 0, 0)),
            ("service_memory", ("SYSGetArguments", END, 0)), ("service_memory", ("SYSGetArguments", 0, END - 12)), ("service_argument", ("SYSGetArguments", DATA + 0x100, DATA + 0x100)),
            ("service_memory", ("SYSGetStandardArgs", END - 12)), ("service_memory", ("_SYSDeserializeStandardArg", END - 8, DATA)), ("service_memory", ("_SYSDeserializeStandardArg", DATA + 0x100, END)),
            ("service_memory", ("SYSLaunchAccount", END - 8)), ("service_memory", ("SYSLaunchSettings", END - 8)), ("service_argument", ("SYSRelaunchTitle", 65, END)),
            ("service_memory", ("SYSRelaunchTitle", 1, END)), ("service_memory", ("SYSSwitchToBrowserForViewer", 0)), ("service_memory", ("_SYSLaunchTitleWithMiiverseData", 1, 2, END, 1))]):
        fault(f"arguments-fault-{i}", key, *call, stop=stop)
    fault("clear-inside", lambda p: (p.put(0, b"x\0"), p.call("SYSSerializeSysArgs", DATA, DATA, 0)), "SYSDeserializeSysArgs", 0x0101A000, 0)


def destinations():
    p = Program()
    for i in range(14):
        p.call("_SYSGetSystemApplicationTitleId", i), p.second()
    text = DATA + 0x400
    p.put(0x400, b"text\0ab\0"), p.put(0x1000, b"\1" * 4095 + b"\0")
    records = [(text, 5, 3, 0), (text, 8, 3, 0), (text, 0, 102, 5), (DATA + 0x1000, 4096, 6, 0), (END, 4097, 105, 0), (END, 0, 104, 4), (END, 0, text, 5), (END, 0, END, 1025), (END, 0, text, 4), (END, 0x7F01, 0, 0)]
    for i, record in enumerate(records):
        p.put(0x40 * i, *record)
    for name in ("SYSLaunchAccount", "_SYSSwitchToMainApp", "SYSPreloadMiniMiiverse", "SYSSwitchToEManual", "SYSSwitchToSyncControllerOnHBM", "SYSSwitchToEShop", "_SYSDirectlyReturnToCaller", "_SYSSwitchTo"):
        p.call(name, 0)
    for i, record in enumerate(records):
        p.call("SYSLaunchAccount", DATA + 0x40 * i)
        if record[2] == text or i == 7:
            p.call("SYSSwitchToBrowserForViewer", DATA + 0x40 * i), p.call("SYSSwitchToEShop", DATA + 0x40 * i) if i != 7 else 0
        if i not in (2, 5, 6, 7, 8):
            p.call("_SYSDirectlyReturnToCaller", DATA + 0x40 * i) if record[0] != END or record[1] > 0x7F00 else 0
        if i in (1, 2, 3, 4):
            p.call("SYSLaunchSettings", DATA + 0x40 * i)
    p.call("_SYSLaunchTitleWithMiiverseData", 1, 2, END, 0x7F01), p.call("_SYSLaunchTitleWithMiiverseData", 1, 2, DATA, 0x7F00), p.call("OSGetShutdownReason")
    p.call("SYSLaunchSettings", DATA + 0x140), p.call("OSGetShutdownReason"), p.call("SYSLaunchSettings", 0), p.call("SYSRelaunchTitle", 0, END), p.call("OSGetShutdownReason")
    done("destinations", p)
    p = Program()
    p.put(0x1000, b"\1" * 4095 + b"\0"), p.put(0, DATA + 0x1000)
    p.call("SYSRelaunchTitle", 1, DATA), p.call("OSGetShutdownReason"), p.call("ProcUIInit", SAVE), p.call(POLL, 1)
    done("relaunch", p)
    fault("relaunch-long", lambda p: (p.put(0x1000, b"\1" * 4095 + b"\0"), p.put(0, DATA + 0x1000, DATA + 0x1FFF)), "SYSRelaunchTitle", 2, DATA)
    fault("relaunch-bound", lambda p: p.put(0x1000, b"\1" * 4096).put(0, DATA + 0x1000), "SYSRelaunchTitle", 1, DATA)


SAMPLE, LONG, RECORDS, RING = 345_313, 1 << 42, DATA + 0x1000, DATA + 0x10000


def wait(p, samples=1, extra=0):
    ticks = int(samples * SAMPLE) + extra
    p.call("OSSleepTicks", ticks >> 32, ticks)


def look(p, count=1):
    p.call("VPADRead", 0, RECORDS, count, OUT), p.peek(OUT)
    # The original has gravity the wrong way round, holds the screen upright and calls a place valid that nobody touches.
    for offset in [*range(0, 0x20, 4), 0x24, 0x28, 0x2C, 0x50, 0x54, 0x5C, 0x64, *range(0x6C, 0xAC, 4)]:
        p.peek(RECORDS + offset)


def script(r, last):
    records, at = [], 0
    while at < last:
        touch = f"{r.randrange(4096)},{r.randrange(4096)}" if r.random() < .5 else "-1,-1"
        sticks = ",".join(str(r.choice([0, 0, 1, -1, 4095, 4096, -4096, 16383, -16383, r.randrange(-16383, 16384)])) for _ in range(4))
        records.append(f"{at},{r.choice([0, 0, 1, 0x8000, 0x7FFFF, r.randrange(1 << 19)]):08x},{sticks},{touch},{r.randrange(2)}")
        at += r.choice([1, 1, 2, 5, r.randrange(1, 20)])
    return records


def gamepad(seed):
    """Random input, settings and waits, with every publication field read back."""
    r = random.Random(seed)
    p = Program()
    names = ["Direction", "DirReviseBase"]
    for i in range(12):
        p.put(0x300 + 36 * i, struct.pack(">9f", *(r.choice([0, 1, -1, .5, r.uniform(-1, 1)]) for _ in range(9))))
    p.put(0x280, bytes(r.getrandbits(8) for _ in range(60)))
    handler = p.routine(lambda p: (p.call("VPADRead", 0, RECORDS + 0xAC0, 2, OUT + 8), p.peek(RECORDS + 0xAC0)), tag=1)
    # The original leaves this off until a title asks.
    for channel in range(2):
        p.call("VPADEnableGyroAccRevise", channel)
    weight = lambda: r.choice([0.0, 1.0, .5, .03125, r.random()])
    choices = [lambda: wait(p, r.choice([.2, 1, 1, 2, 3, 7, 20]))] * 8 + [lambda: look(p, r.choice([0, 1, 1, 17]))] * 5 + [
        lambda: p.call("VPADSetBtnRepeat", 0, floats=[r.choice([0.0, .015625, .02, .1]), r.choice([0.0, .0078125, .0055, .03])]),
        lambda: p.call("VPADSetStickOrigin", r.randrange(2)), lambda: p.call("VPADEnableStickCrossClamp", r.randrange(2)) if r.random() < .3 else None,
        lambda: p.call("VPADSetGyro" + r.choice(names), 0, DATA + 0x300 + 36 * r.randrange(12)), lambda: p.call("VPADSetGyroDirReviseParam", 0, floats=[weight()]),
        lambda: p.call(r.choice(["VPADEnableGyroDirRevise", "VPADDisableGyroDirRevise", "VPADEnableGyroAccRevise"]), r.randrange(2)),
        lambda: p.call("VPADSetGyroAccReviseParam", 0, floats=[weight(), .4]), lambda: p.call("VPADControlMotor", 0, DATA + 0x280 + r.randrange(40), r.choice([0, 1, 7, 60, 120, 121, 256])),
        lambda: p.call("VPADStopMotor", r.randrange(2)), lambda: p.call("VPADBASEGetHeadphoneStatus", r.randrange(2)), lambda: p.call("VPADSetSamplingCallback", 0, r.choice([0, handler])),
        lambda: p.call("VPADGetTPCalibratedPoint", r.randrange(2), OUT + 0x10, RECORDS + r.choice([0x52, 0, 2]))]
    look(p)
    for _ in range(70):
        r.choice(choices)()
    p.call("VPADSetSamplingCallback", 0, 0), look(p, 16)
    for at in range(RECORDS, RECORDS + 0xC18, 0xAC):
        for offset in (0x20, 0x30, 0x34, 0x58, 0x60, 0x68):
            p.poke(at + offset, 0)
    done(f"gamepad-{seed}", p, (RECORDS, 0xC18), limit=LONG, script=script(r, 150) if seed else ())


def samples():
    # Controls of several remotes, a masked interval, a thread that ends inside its handler and an alarm.
    p = Program()
    p.call("OSInitEvent", DATA + 0x900, 0, 1)
    pad = p.routine(lambda p: (p.call("VPADRead", 0, RECORDS, 16, OUT), p.peek(RECORDS), wait(p, .4)), tag=1)
    remote = p.routine(tag=2)
    signal = p.routine(lambda p: p.call("OSSignalEvent", DATA + 0x900), tag=3)
    for channel in range(4):
        p.call("KPADSetControlDpdCallback", channel, remote), p.call("KPADSetControlMplsCallback", channel, remote)
    p.call("KPADEnableDPD", 0), p.call("KPADInit"), p.call("KPADEnableDPD", 2), p.call("KPADEnableMpls", 2, 4), p.call("KPADEnableMpls", 2, 5)
    p.call("KPADEnableMpls", 0, 7), p.call("KPADEnableDPD", 1), p.call("VPADSetSamplingCallback", 0, pad)
    wait(p, 3)
    old = p.call("OSDisableInterrupts")
    p.call("KPADDisableDPD", 1), p.call("KPADDisableMpls", 0), p.call("KPADEnableDPD", 5), wait(p, 3), p.call("KPADSetControlDpdCallback", 1, remote)
    p.call("OSRestoreInterrupts", old), wait(p, 2)
    p.call("KPADEnableDPD", 1), p.call("KPADEnableDPD", 3), p.call("WPADDisconnect", 1), wait(p, 1.2), p.call("KPADSetControlDpdCallback", 3, 0), wait(p, 2)
    p.call("KPADSetMaxControllers", 7), p.call("KPADSetControlDpdCallback", 6, remote), p.call("KPADEnableDPD", 6), wait(p, 1.1), p.call("KPADSetMaxControllers", 4), wait(p, 2)
    p.call("KPADEnableDPD", 0), p.call("KPADReset"), wait(p, 2), p.call("VPADSetSamplingCallback", 0, remote), wait(p, 2), p.call("VPADSetSamplingCallback", 0, 0)
    p.call("KPADSetControlDpdCallback", 2, signal), p.call("KPADEnableDPD", 2), p.call("OSWaitEvent", DATA + 0x900), p.call("OSGetUPID")
    done("controls", p, limit=LONG, script=["1,00008000,16383,0,0,0,-1,-1,0", "9,00000001,0,0,0,0,-1,-1,1"])

    p = Program()
    ending = p.routine(lambda p: p.call("OSExitThread", 37), tag=1)
    worker = p.routine(lambda p: (p.call("VPADSetSamplingCallback", 0, ending), wait(p, 5)), tag=2)
    old = p.call("OSDisableInterrupts")
    p.call("OSCreateThread", DATA + 0x2000, worker, 0, 0, DATA + 0x6000, 0x2000, 30, 4), p.call("OSResumeThread", DATA + 0x2000), p.call("OSJoinThread", DATA + 0x2000, OUT), p.peek(OUT)
    p.call("VPADSetSamplingCallback", 0, p.routine(tag=3)), p.call("OSRestoreInterrupts", old), wait(p, 3)
    done("sampling-exit", p, limit=LONG)
    for i, limit in enumerate([6_906_249, 6_906_250, 6_906_251, 6_906_262, 13_812_500]):
        p = Program()
        p.call("VPADSetSamplingCallback", 0, p.routine(lambda p: p.call("VPADRead", 0, RECORDS, 1, 0))), wait(p, 2.5)
        done(f"sampling-limit-{i}", p, limit=limit, stop="cycle_limit", script=["1,00008000,16383,0,0,0,-1,-1,0"])
    p = Program()
    p.call("VPADSetSamplingCallback", 0, p.routine())
    p.value(1, 32), wait(p, 2)
    done("sampling-stack", p, limit=LONG, stop="service_memory")
    # A handler that outlasts the interval leaves its thread no time of its own.
    p = Program()
    p.call("VPADSetSamplingCallback", 0, p.routine(lambda p: wait(p, 1.5))), wait(p)
    done("sampling-starved", p, limit=100_000_000, stop="cycle_limit")
    p = Program()
    p.call("OSInitEvent", DATA + 0x900, 0, 1), p.call("KPADInit"), p.call("KPADEnableDPD", 1), p.call("OSWaitEvent", DATA + 0x900)
    done("devices-deadlock", p, limit=LONG, stop=None)


def microphone():
    p = Program(size=0x18000)
    state = lambda: (p.call("MICGetStatus", 1, OUT), p.peek(OUT), p.peek(OUT + 4), p.peek(OUT + 8), p.call("VPADRead", 0, RECORDS, 1, 0), p.peek(RECORDS + 0xA0))
    p.put(0x10000, b"\x55" * 0x5000)
    for instance, size, ring in [(1, 0x2800, RING), (0, 0x27FF, RING), (0, 0x100001, RING), (0, 0x2800, RING + 4), (0, 0x2800, RING), (0, 0x2800, RING)]:
        words(p, DATA, size, ring), p.call("MICInit", instance, 5, DATA, OUT), p.peek(OUT)
    state(), p.call("MICSetDataConsumed", 1, 0), p.call("MICClose", 1), p.call("MICOpen", 0), p.call("MICOpen", 1), p.call("MICSetState", 1, 31, 0xCAFEBABE), p.call("MICSetState", 1, 32, 1)
    for index in (0, 31, 32, -1):
        p.call("MICGetState", 1, index, OUT), p.peek(OUT)
    for samples in (.01, .5, 1, 70, 5, 100, 1):
        wait(p, samples), state(), p.poke(RING, 0xABCD1234), p.call("MICSetDataConsumed", 1, 70), p.call("MICSetDataConsumed", 1, 0x2801), state(), p.peek(RING)
    p.call("MICClose", 1), p.call("MICClose", 1), wait(p), state(), p.call("MICOpen", 1), p.call("MICOpen", 1), wait(p), state(), p.call("MICUninit", 1), p.call("MICUninit", 1), state()
    # Released storage ends the capture.
    block = p.call("MEMAllocFromDefaultHeapEx", 0x5000, 64)
    p.poke(DATA + 4, block), p.call("MICInit", 0, 0, DATA, OUT), p.call("MICOpen", 2), wait(p, 1), p.call("MICGetStatus", 2, OUT), p.peek(OUT + 4)
    p.call("MEMFreeToDefaultHeap", block), p.call("MICGetStatus", 2, OUT), wait(p, 2)
    for name in ("Open", "OpenQuery", "Close", "GetState", "GetStatus", "SetDataConsumed", "SetState", "Start", "Stop"):
        for handle, selector in [(1, 0), (1, 11), (1, 12), (0, 0), (-1, 0)]:
            p.call("USBMIC" + name, handle, selector, 1)
    done("microphone", p, (RING, 0x5000), limit=LONG)
    ready = lambda p: (words(p, DATA, 0x2800, RING), p.call("MICInit", 0, 0, DATA, OUT))
    wide = lambda name, prepare, *call, stop="service_argument": (lambda p: (prepare(p), p.call(*call), cases.append((name, p.image(), 100_000, stop))))(Program(size=0x18000))
    wide("microphone-state", ready, "MICGetState", 1, 0, RING), wide("microphone-read", ready, "VPADRead", 0, RING, 1, 0), wide("microphone-motion", ready, "KPADSetMplsWorkarea", RING)
    wide("microphone-extra", ready, "KPADInitEx", RING, 4), wide("microphone-error", lambda p: words(p, DATA, 0x2800, RING), "MICInit", 0, 0, DATA, RING + 0x4FFC)
    wide("microphone-zero", lambda p: words(p, DATA, 0x2800, 0), "MICInit", 0, 0, DATA, OUT, stop="service_memory"), wide("microphone-self", lambda p: words(p, DATA, 0x2800, DATA), "MICInit", 0, 0, DATA, OUT)
    wide("microphone-output", lambda p: 0, "MICInit", 1, 0, 1, 0, stop="service_memory")


def remotes():
    p = Program(size=0x18000)
    at = p.routine()
    each = lambda: [p.call(name, channel, param, 1) for name in ("WPADGetInfoAsync", "WPADControlSpeaker", "WPADControlDpd") for channel in (0, 3, 4, 6, 7) for param in (0, 1, 2, 3, 5, 6)]
    probe = lambda: [(p.call(name, channel, OUT), p.peek(OUT)) for name in ("WPADProbe", "WPADIsMplsAttached") for channel in (0, 5, 9)]
    read = lambda: (p.call("KPADReadEx", 0, RECORDS, 1, OUT), p.peek(OUT), p.call("KPADReadEx", 9, 1, 0, 0))
    each(), probe(), read(), p.call("WPADStartSyncDevice")
    for count in (0, 1, 20, 21):
        p.call("WPADSendStreamData", 0, 1, count), p.call("WPADSendStreamData", 4, 1, count), p.call("WPADSendStreamData", 0, 0, count)
    p.call("WPADInit"), each(), probe(), read(), p.call("WPADSendStreamData", 0, 1, 1)
    for name, value in [("WPADEnableWiiRemote", 0), ("WPADEnableURCC", 2), ("WPADEnableURCC", 0), ("WPADEnableWiiRemote", 1)]:
        p.call(name, value), p.call("WPADStartSyncDevice"), p.call("WPADStartSyncDevice")
    wait(p, 179), p.call("WPADStartSyncDevice"), wait(p, 2), p.call("WPADStartSyncDevice")
    for name in ("WPADSetExtensionCallback", "KPADSetConnectCallback", "KPADSetSamplingCallback"):
        for channel in (0, 6, 7):
            p.call(name, channel, at if channel < 7 else 1), p.call(name, channel, 0)
    for name, last in [("HPADSetConnectCallback", 7), ("HPADSetGgggConnectCallback", 1), ("HPADSetSamplingCallback", 1)]:
        p.call(name, last, at), p.call(name, last + 1, 1), p.call(name, 0, at), p.call(name, last, 0)
    for _ in range(2):
        for port in (0, 7, 8):
            p.call("HPADRead", port, 1, 16), p.call("HPADRead", port, 1, 1), p.call("HPADControlMotor", port, 2), p.call("HPADControlMotor", port, 3)
        p.call("HPADInit")
    for limit, count in [(5, 0), (7, 14), (4, 7), (7, 28), (4, 4)]:
        p.call("KPADSetMaxControllers", limit), p.call("KPADInitEx", RING, count) if count % 7 == 0 else 0, p.call("KPADSetMaxControllers", 4), p.call("KPADSetMaxControllers", 7)
    p.call("KPADInitEx", RING, 14), p.call("KPADInitEx", RING, 7), read(), p.call("KPADSetMplsWorkarea", RING + 0x1000), p.call("KPADSetMplsWorkarea", RING + 0x1000), p.call("KPADSetMplsWorkarea", 0)
    p.call("KPADInit"), p.call("KPADInitEx", 1, 0), p.call("KPADGetMplsWorkSize")
    for i, value in enumerate((0, 2, 1)):
        p.call("KPADSetMplsZeroDriftMode", i, value), p.call("KPADGetMplsZeroDriftMode", i, OUT), p.peek(OUT)
    p.call("KPADReset"), p.call("KPADGetMplsZeroDriftMode", 1, OUT), p.peek(OUT)
    p.put(0x300, struct.pack(">9f", 0, 1, -1, .5, 0, 0, 0, 0, 0))
    p.call("KPADSetMplsDirection", 6, DATA + 0x300), p.call("KPADSetMplsDirReviseBase", 6, DATA + 0x300)
    for name in ("KPADSetAccParam", "KPADSetDistParam", "KPADSetHoriParam", "KPADSetPosParam", "KPADSetBtnRepeat", "KPADSetMplsDirReviseParam", "KPADSetMplsDpdReviseParam", "VPADSetAccParam"):
        p.call(name, 1, floats=[.125, .875])
    for name in ("KPADEnableMplsDirRevise", "KPADDisableMplsDirRevise", "KPADEnableMplsDpdRevise", "KPADDisableMplsDpdRevise", "KPADEnableStickCrossClamp", "WPADControlMotor", "WPADGetSpeakerVolume",
                 "WPADGetBatteryLevel", "WBCSetupCalibration", "WPADCanSendStreamData"):
        p.call(name, 6, 1)
    p.call("KPADSetFSStickClamp", 0x100, 0x17F), p.call("WPADRegisterAllocator", at, at), p.call("WPADRegisterAllocator", 0, 0)
    p.call("WPADSetAutoSleepTime", 0x107), p.call("WPADResetAutoSleepTimeCount", 6), wait(p, 400)
    for i in range(3):
        p.call("VPADInit"), p.call("VPADGetLcdMode", i, OUT), p.peek(OUT), p.call("VPADRead", i, RECORDS, 1, OUT), p.peek(OUT)
        if i < 2:
            p.call("VPADGetTVMenuStatus", i), p.call("VPADSetGyroZeroDriftMode", i, 3 - i), p.call("VPADGetGyroZeroDriftMode", i, OUT), p.peek(OUT)
    done("remotes", p, limit=LONG)

    nan, inf = float("nan"), float("inf")
    aligned = lambda p: (p.put(0x300, struct.pack(">9f", 0, 1, -1, .5, 0, 0, 0, 0, nan)), p.call("KPADInit"))
    for i, (stop, floats, *call) in enumerate([
            ("service_argument", (), "KPADInitEx", RECORDS, 7), ("service_argument", (), "KPADInitEx", RECORDS, -1), ("service_memory", (), "KPADInitEx", RECORDS + 1, 4),
            ("service_argument", (), "KPADSetFSStickClamp", 0xFF, 127), ("service_argument", (), "KPADSetFSStickClamp", 20, 20), ("service_argument", (), "KPADSetFSStickClamp", 1, 128),
            ("service_argument", (), "KPADEnableMpls", 0, 6), ("service_argument", (), "KPADSetControlDpdCallback", 7, 0), ("service_memory", (), "KPADSetControlMplsCallback", 0, DATA),
            ("service_argument", (), "WPADRegisterAllocator", 0, 0x02000000), ("service_memory", (), "WPADRegisterAllocator", 0x02000000, DATA), ("service_argument", (), "WPADControlMotor", 7, 1),
            ("service_argument", (nan, 1.0), "KPADSetHoriParam", 0), ("service_argument", (-.01, 1.0), "KPADSetAccParam", 0), ("service_argument", (0.0, inf), "KPADSetDistParam", 0),
            ("service_argument", (inf, 0.0), "VPADSetAccParam", 0), ("service_argument", (3600.1, 0.0), "KPADSetBtnRepeat", 0), ("service_argument", (1.00001,), "VPADSetGyroDirReviseParam", 0),
            ("service_argument", (.25, -1.0), "VPADSetGyroAccReviseParam", 0), ("service_argument", (0.0, 3601.0), "VPADSetBtnRepeat", 0), ("service_argument", (), "VPADSetGyroDirection", 0, DATA + 0x300),
            ("service_memory", (), "KPADSetMplsDirection", 0, END - 32), ("service_argument", (), "KPADSetMplsZeroDriftMode", 0, 3), ("service_argument", (), "VPADSetGyroZeroDriftMode", 0, 4),
            ("service_argument", (), "VPADGetTVMenuStatus", 2), ("service_memory", (), "VPADSetSamplingCallback", 0, DATA), ("service_memory", (), "HPADSetConnectCallback", 7, 0x02000001),
            ("service_argument", (), "VPADRead", 0, RECORDS, 1, RECORDS + 4), ("service_memory", (), "VPADRead", 0, END - 4, 1, OUT), ("service_memory", (), "VPADRead", 0, RECORDS, 1, 1),
            ("service_memory", (), "VPADControlMotor", 0, END - 14, 1), ("service_memory", (), "VPADGetTPCalibratedPoint", 0, RECORDS + 1, RECORDS), ("service_memory", (), "VPADGetTPCalibratedPoint", 0, RECORDS, 1),
            ("service_memory", (), "WPADProbe", 0, 1), ("service_argument", (), "WENCGetEncodeData", RECORDS, 2, 0, 0, 0), ("service_argument", (), "WENCGetEncodeData", RECORDS, 0, RECORDS + 16, 16, OUT),
            ("service_argument", (), "WENCGetEncodeData", DATA, 1, RECORDS, 4, OUT), ("service_memory", (), "WENCGetEncodeData", RECORDS, 0, 1, 4, OUT), ("service_argument", (), "WENCGetEncodeData", RECORDS, 0, 0, 0x100001, 0)]):
        p = Program()
        aligned(p), p.call(*call, floats=floats)
        cases.append((f"devices-fault-{i}", p.image(), 100_000, stop))


def speaker():
    r = random.Random(9)
    p = Program()
    value, pcm = 0, []
    for i in range(3000):
        value = r.choice([value, 32767, -32768, max(-32768, min(32767, value + r.randrange(-3000, 3000)))]) if i % 700 > 300 else r.randrange(-200, 200)
        pcm.append(value)
    p.put(0x1000, struct.pack(">3000h", *pcm))
    for i, (start, count) in enumerate([(0, 0), (0, 1), (1, 40), (41, 41), (82, 1500), (1582, 1417)]):
        p.call("WENCGetEncodeData", DATA, int(i > 2), DATA + 0x1000 + 2 * start, count, DATA + 0x3000 + i * 0x400), p.peek(DATA), p.peek(DATA + 4)
    # The output may overlap its own samples.
    p.call("WENCGetEncodeData", DATA, 1, DATA + 0x1002, 600, DATA + 0x1101), p.call("WENCGetEncodeData", DATA, 1, DATA + 0x1802, 600, DATA + 0x1801)
    done("speaker", p, (DATA, 0x5000))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--original", type=Path, required=True)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/wii-u")
    parser.add_argument("--only", default="")
    args = parser.parse_args()
    arenas(), limits(), lifetime(), allocators(), caches(), library(), startup()
    identity(), configuration(), registers(), activity(), foreground(), arguments(), destinations()
    samples(), microphone(), remotes(), speaker()
    for seed in range(24):
        gamepad(seed)
    for seed in range(40):
        random_foreground(seed)
    for seed in range(24):
        heaps(seed, (0, 1, 2, 5, 6, 4)[seed % 6])
    cases = [c for c in cases if args.only in c[0]]
    sys.exit(0 if compare(args.exe.resolve(), args.original.resolve(), cases) else 1)
