"""Drive the graphics services with synthetic programs and compare both Wii U runners."""
import argparse
from pathlib import Path
import random
import struct
import sys

from check import ROOT, module, words
from program import DATA, LOG, Program, SLOTS, compare, load

STAGING = DATA + 0x10000
STAGED = 0x40000
END = 0x50000000
CODE = 0x02000000
VIDEO = 0x18000000
POOL = VIDEO + 0x700000
CTX = VIDEO + 0x710000
COPIED = VIDEO + 0x720000
LIST = VIDEO + 0x730000
OUT = DATA + 0x200
RECORD = DATA + 0x400
COLOUR = VIDEO
DEPTH = VIDEO + 0x100000
AUX = VIDEO + 0x200000
PERIOD = 20_718_750
CONTEXT = 0xA100
STAGES = ("Pixel", "Vertex", "Geometry")
cases = []
used = set()


def bits(value):
    return struct.unpack(">I", struct.pack(">f", value))[0]


def little(*values):
    return struct.pack(f"<{len(values)}I", *values)


class Guest(Program):
    def __init__(self, start=True, context=False):
        super().__init__(size=0x10000 + STAGED)
        self.staged = STAGING
        self.marks = []
        if start:
            self.write(DATA, 1, POOL, 2, 0x2000, 0)
            self.gx("Init", DATA)
        if context:
            self.gx("SetupContextStateEx", CTX, 0)

    def stage(self, data):
        """Address of these bytes in the program's own data."""
        at = self.staged
        assert at + len(data) <= STAGING + STAGED
        self.data[at - DATA:at - DATA + len(data)] = data
        self.staged += len(data) + 3 & ~3
        return at

    def write(self, at, *values):
        """Copy words or bytes to memory when the program gets here."""
        data = b"".join(v if isinstance(v, bytes) else struct.pack(">I", v & 0xFFFFFFFF) for v in values)
        if not data:
            return
        size = 4 if isinstance(at, int) and at % 4 == 0 and len(data) % 4 == 0 else 1
        self.value(10, self.stage(data) - size)
        self.value(11, at)
        self.code += [0x396B0000 | -size & 0xFFFF, *load(12, len(data) // size), 0x7D8903A6]
        self.code += [0x850A0004, 0x950B0004] if size == 4 else [0x8D0A0001, 0x9D0B0001]
        self.code.append(0x4200FFF8)

    def fill(self, at, byte, size):
        assert size % 4 == 0
        self.value(11, at - 4)
        self.code += [*load(12, byte * 0x01010101), *load(10, size // 4), 0x7D4903A6, 0x958B0004, 0x4200FFFC]

    def floats(self, *values):
        if values:
            self.code += load(11, self.stage(struct.pack(f">{len(values)}f", *values)))
            self.code += [0xC00B0000 | i + 1 << 21 | i * 4 for i in range(len(values))]

    def gx(self, name, *args, f=()):
        name = name if name in SLOTS else "GX2" + name
        used.add(name)
        self.floats(*f)
        result = self.call(name, *args)
        self.marks.append((name, len(self.code), self.steps))
        return result

    def low(self):
        """Log the second result word."""
        self.code.append(0x7C832378)
        return self.keep()

    def sum(self, at, size):
        """Log a digest of memory."""
        assert size % 4 == 0 and size
        self.value(5, at)
        self.code += [0x38A5FFFC, 0x38600000, *load(6, size // 4), 0x7CC903A6,
                      0x84850004, 0x5463283E, 0x7C632278, 0x386307F1, 0x4200FFF0]
        return self.keep()

    def function(self, *code):
        """Place a routine out of line."""
        self.code += [0x48000000 | 4 * (len(code) + 1), *code]
        return CODE + 4 * (len(self.code) - len(code))

    def recorder(self, at):
        """A callback that appends its first two arguments at `at`, whose first word counts them."""
        return self.function(*load(11, at), 0x818B0000, 0x398C0001, 0x918B0000, 0x558C1838, 0x7D6B6214,
                             0x906B0000, 0x908B0004, 0x38600000, 0x4E800020)

    def state(self):
        self.sum(CTX, CONTEXT & ~3)

    def fork(self):
        other = object.__new__(type(self))
        other.__dict__ = {**self.__dict__, "code": self.code[:], "data": self.data[:], "marks": self.marks[:]}
        return other

    def fault(self, label, name, *args, f=(), kind="service_argument", limit=200_000_000):
        """Add a program that ends here with a refused call."""
        other = self.fork()
        other.gx(name, *args, f=f)
        cases.append((label, other, (), limit, kind))

    def memory_fault(self, label, name, *args, f=()):
        self.fault(label, name, *args, f=f, kind="service_memory")

    def done(self, label, *ranges, limit=20_000_000, stop="returned"):
        cases.append((label, self, ranges, limit, stop))

    def surface(self, at, width, height, code, mode, base=0, *, dim=1, depth=1, mips=1, aa=0, usage=1,
                mip_base=0, swizzle=0, view=(), size=None):
        """A surface with its sizes calculated in the program, then the fields of its view."""
        record = [dim, width, height, depth, mips, code, aa, usage, 0, base, 0, mip_base, mode, swizzle, 0, 0] + [0] * 13
        view = list(view) or [0, 0, 1]
        record += view + [0] * ((size or 39) - 29 - len(view))
        self.write(at, *record)
        self.gx("CalcSurfaceSizeAndAlignment", at)
        if base:
            self.write(at + 36, base)
        if mip_base:
            self.write(at + 44, mip_base)

    def texture(self, at, *args, swizzle_map=0x00010203, mips=1, layers=1, **options):
        self.surface(at, *args, mips=mips, view=(0, mips, 0, layers, swizzle_map), **options)
        self.gx("InitTextureRegs", at)


def dma():
    p = Guest(False)
    at = DATA + 1
    for mode in range(4):
        p.write(at, bytes(range(10)))
        p.gx("DMAECopyMem", at + 1, at, 2, mode)
        stamp = p.low()
        p.sum(DATA, 12)
        p.gx("DMAEWaitDone", 0, stamp), p.gx("DMAEWaitDone", 0, stamp + 1)
    p.gx("DMAECopyMem", 0, 0, 0, 3), p.low()
    for i, (size, mode) in enumerate([(1, 3), (0x40000000, 0), (2, 4)]):
        p.fault(f"dma-refused-{i}", "DMAECopyMem", at, at + 1, size, mode)
    p.memory_fault("dma-destination", "DMAECopyMem", END - 4, 0, 2, 0)
    p.memory_fault("dma-source", "DMAECopyMem", at, END - 4, 2, 0)
    p.gx("Shutdown"), p.gx("DMAEWaitDone", 1, 0)
    p.done("dma", (DATA, 32))


def session():
    p = Guest(False)
    p.gx("TempGetGPUVersion"), p.gx("GetGPUTimeout"), p.gx("GetSystemTVScanMode")
    p.fault("flush-before-init", "Flush")
    p.write(DATA, 7, 1, 8, DATA + 32, 0), p.write(DATA + 32, END)
    p.memory_fault("init-argument-vector", "Init", DATA)
    p.fill(DATA, 1, 65 * 8), p.fault("init-unterminated", "Init", DATA)
    p.write(DATA, 1, DATA + 4, 0), p.memory_fault("init-pool-alignment", "Init", DATA)
    p.gx("Invalidate", 0xFFFFFFFF, 0, 0xFFFFFFFF), p.gx("Invalidate", 0, 0xFFFFFFFF, 0)
    p.memory_fault("invalidate-range", "Invalidate", 0, END - 1, 2)
    p.fault("invalidate-flags", "Invalidate", 0x200, DATA, 1)
    p.fill(POOL, 0xB4, 0x2000)
    p.write(DATA, 2, 0x2000, 77, 0x999, 1, POOL, 0)
    p.gx("Init", DATA), p.sum(POOL, 0x2000)
    p.gx("GetLastSubmittedTimeStamp"), p.low()
    for _ in range(3):
        p.gx("Flush"), p.gx("GetLastSubmittedTimeStamp"), p.low()
    p.gx("DrawDone"), p.gx("GetRetiredTimeStamp"), p.low()
    p.write(DATA, b"tag %s\0\0")
    for verify in (0, 3, 1, 2):
        p.gx("SetVerifyLevel", verify), p.gx("DebugTagUserString", DATA, 0xFFFFFFFF)
        p.gx("DebugTagUserStringVA", DATA, DATA + 128)
    p.memory_fault("tag-arguments", "DebugTagUserStringVA", DATA, END - 8)
    p.fault("verify-level", "SetVerifyLevel", 4)
    p.gx("GetLastSubmittedTimeStamp"), p.low()
    p.gx("WaitTimeStamp", 0, 1), p.gx("WaitTimeStamp", 0, 0)
    p.fault("wait-future", "WaitTimeStamp", 0, 0x7FFFFFFF, kind="returned", limit=20_000_000_000)
    p.gx("Shutdown"), p.gx("Shutdown")
    p.write(DATA, 1, POOL, 2, 0x2000, 0), p.gx("Init", DATA)
    p.gx("Flush"), p.gx("GetLastSubmittedTimeStamp"), p.low()
    p.done("session")


def controls():
    """Prepared records, direct calls and lists for every state setter."""
    rng = random.Random(5)
    flag = lambda: rng.randrange(2)
    real = lambda low=0, high=100: rng.uniform(low, high)
    table = {
        "AlphaTest": (2, lambda: ([flag(), rng.randrange(8)], [real(-1, 2)])),
        "AlphaToMask": (1, lambda: ([flag(), rng.randrange(5)], [])),
        "BlendConstantColor": (4, lambda: ([], [real() for _ in range(4)])),
        "BlendControl": (2, lambda: ([rng.randrange(8), rng.randrange(21), rng.randrange(21), rng.randrange(5), flag(),
                                      rng.randrange(21), rng.randrange(21), rng.randrange(5)], [])),
        "ColorControl": (1, lambda: ([rng.randrange(16) * 17, rng.randrange(256), flag(), flag()], [])),
        "DepthStencilControl": (1, lambda: ([flag(), flag(), rng.randrange(8), flag(), flag()] + [rng.randrange(8) for _ in range(8)], [])),
        "PolygonControl": (1, lambda: ([flag() for _ in range(4)] + [rng.randrange(3), rng.randrange(3), flag(), flag(), flag()], [])),
        "PolygonOffset": (5, lambda: ([], [real(-9, 9) for _ in range(5)])),
        "StencilMask": (2, lambda: ([rng.randrange(1 << 32) for _ in range(6)], [])),
        "TargetChannelMasks": (1, lambda: ([rng.randrange(1 << 32) for _ in range(8)], [])),
        "Scissor": (2, lambda: ([rng.randrange(8191) for _ in range(4)], [])),
        "Viewport": (12, lambda: ([], [real(-50), real(-50), rng.choice([0, 1280, real(-10, 2000)]), real(-10, 900), real(0, 1), real(0, 1)])),
        "RasterizerClipControl": (0, lambda: ([flag(), flag()], [])),
        "RasterizerClipControlEx": (0, lambda: ([flag(), flag(), flag()], [])),
        "CullOnlyControl": (0, lambda: ([flag(), flag(), flag()], [])),
        "PointLimits": (0, lambda: ([], [real(0, 50), real(50, 100)])),
        "LineWidth": (0, lambda: ([], [real()])),
        "PointSize": (0, lambda: ([], [real(), real()])),
        "MinTessellationLevel": (0, lambda: ([], [real(1, 64)])),
        "MaxTessellationLevel": (0, lambda: ([], [real(1, 64)])),
        "PrimitiveRestartIndex": (0, lambda: ([rng.randrange(1 << 32)], [])),
        "AAMode": (0, lambda: ([rng.randrange(4)], [])),
        "Tessellation": (0, lambda: ([rng.randrange(3), rng.choice([2, 4, 19]) | 128 * flag(), rng.choice([0, 1, 4, 9])], [])),
        "SpecialState": (0, lambda: ([rng.randrange(9), flag()], [])),
        "DefaultState": (0, lambda: ([], [])),
        "DepthOnlyControl": (0, lambda: ([flag(), flag(), rng.randrange(8)], [])),
        "StreamOutEnable": (0, lambda: ([flag()], [])),
        "HiStencilInfo": (0, lambda: ([0], [])),
    }
    for listed in (False, True):
        for part in range(4):
            p = Guest(context=True)
            for name, (size, make) in list(table.items())[part::4]:
                p.fill(OUT, 0x77, 64)
                if listed:
                    p.fill(LIST, 0xCC, 1024), p.gx("BeginDisplayListEx", LIST, 1024, 0)
                for _ in range(3):
                    if size:
                        args, f = make()
                        p.gx(f"Init{name}Reg", OUT, *args, f=f), p.sum(OUT, 64)
                        p.gx(f"Set{name}Reg", OUT)
                        if not listed:
                            p.state()
                    args, f = make()
                    p.gx(f"Set{name}", *args, f=f)
                    if not listed:
                        p.state()
                if listed:
                    p.state()
                    length = p.gx("EndDisplayList", LIST)
                    p.sum(LIST, 1024)
                    p.gx("CallDisplayList", LIST, length), p.state()
                    p.gx("DirectCallDisplayList", LIST, length), p.state()
            p.done(f"controls-{'list' if listed else 'direct'}-{part}", limit=80_000_000)
    p = Guest(context=True)
    for name, args, f in [
        ("SetAlphaTest", [1, 8], [0.5]), ("SetAlphaTest", [1, 3], [float("inf")]), ("SetAlphaToMask", [1, 5], []),
        ("SetBlendControl", [8, 0, 0, 0, 0, 0, 0, 0], []), ("SetBlendControl", [0, 21, 0, 0, 0, 0, 0, 0], []),
        ("SetBlendControl", [0, 0, 0, 5, 0, 0, 0, 0], []), ("SetColorControl", [0xC3, 0, 0, 0], []),
        ("SetDepthOnlyControl", [1, 1, 8], []), ("SetScissor", [8192, 0, 8192, 1], []), ("SetScissor", [0xFFFFFFFF, 0, 1, 1], []),
        ("SetViewport", [], [0, 0, float("nan"), 1, 0, 1]), ("SetPolygonControl", [2, 0, 0, 0, 0, 0, 0, 0, 0], []),
        ("SetPolygonControl", [0, 0, 0, 0, 3, 0, 0, 0, 0], []), ("SetLineWidth", [], [8192.0]), ("SetPointSize", [], [-1.0, 1.0]),
        ("SetPointLimits", [], [3.0, 2.0]), ("SetMinTessellationLevel", [], [0.5]), ("SetMaxTessellationLevel", [], [64.5]),
        ("SetAAMode", [4], []), ("SetTessellation", [3, 2, 0], []), ("SetTessellation", [0, 5, 0], []),
        ("SetTessellation", [0, 2, 2], []), ("SetSpecialState", [9, 1], []),
        ("SetPolygonOffset", [], [3e38, 3e38, 1.0, 1.0, 1.0]),
    ]:
        p.fault(f"refused-{len(cases)}-{name}", name, *args, f=f)
    for name, (size, _) in table.items():
        if size:
            p.memory_fault(f"record-end-{name}", f"Set{name}Reg", END - size * 4 + 4)
            p.memory_fault(f"record-odd-{name}", f"Init{name}Reg", OUT + 2, 0, 0, 0, 0, 0, 0, f=[0] * 6)
    p.fill(OUT, 0xFF, 64)
    for name, (size, _) in table.items():
        if size:
            p.fault(f"record-ones-{name}", f"Set{name}Reg", OUT, kind="returned" if name in (
                "AlphaToMask", "DepthStencilControl", "StencilMask", "TargetChannelMasks", "Scissor", "ColorControl") else "service_argument")


def lists():
    p = Guest(context=True)
    p.fill(LIST, 0xAA, 512)
    p.gx("GetCurrentDisplayList", OUT, OUT + 4), p.gx("BeginDisplayListEx", LIST, 256, 0)
    p.gx("GetCurrentDisplayList", OUT, OUT + 4), p.sum(OUT, 8)
    p.gx("GetCurrentDisplayList", 0, 0)
    p.fault("list-nested", "BeginDisplayListEx", LIST + 256, 256, 0)
    p.fault("list-end-other", "EndDisplayList", LIST + 32)
    p.gx("SetPrimitiveRestartIndex", 0x1234), p.gx("SetAAMode", 2)
    length = p.gx("EndDisplayList", LIST)
    p.sum(LIST, 512)
    p.fault("list-end-twice", "EndDisplayList", LIST)
    p.gx("CallDisplayList", LIST, length), p.state()
    p.gx("CallDisplayList", LIST, 0), p.gx("DirectCallDisplayList", LIST, 0)
    p.memory_fault("list-call-odd", "CallDisplayList", LIST + 2, 32)
    p.memory_fault("list-call-end", "CallDisplayList", END - 32, 64)
    p.fault("list-call-length", "CallDisplayList", LIST, 33)
    p.fault("list-size", "BeginDisplayListEx", LIST, 33, 0)
    p.memory_fault("list-alignment", "BeginDisplayListEx", LIST + 4, 64, 0)
    # A list that copies, calls and then extends another.
    second = LIST + 0x1000
    p.gx("BeginDisplayListEx", second, 512, 1)
    p.gx("CopyDisplayList", LIST, length), p.gx("CallDisplayList", LIST, length), p.gx("SetAAMode", 1)
    nested = p.gx("EndDisplayList", second)
    p.sum(second, 512)
    p.gx("DirectCallDisplayList", second, nested), p.state()
    p.gx("CopyDisplayList", LIST, length), p.state()
    # A list that calls itself.
    p.gx("BeginDisplayListEx", second, 64, 0), p.gx("CallDisplayList", second, 64), p.gx("EndDisplayList", second)
    p.sum(second, 64), p.fault("list-recursion", "CallDisplayList", second, 64)
    # Full without a handler.
    p.gx("BeginDisplayListEx", second, 32, 0), p.gx("SetPrimitiveRestartIndex", 1)
    p.fault("list-overrun", "SetViewport", f=[0, 0, 1, 1, 0, 1])
    p.gx("EndDisplayList", second)
    p.done("lists")

    for replacement in (32, 256):
        p = Guest(context=True)
        new = LIST + 0x2000
        handler = p.function(*load(11, OUT), 0x906B0040, 0x908B0044, *load(12, new), 0x918B0008,
                             *load(12, replacement), 0x918B000C, 0x4E800020)
        p.fill(new, 0xBB, 512), p.fill(LIST, 0xAA, 64)
        p.gx("SetEventCallback", 4, handler, OUT)
        p.gx("BeginDisplayListEx", LIST, 32, 0), p.gx("SetPrimitiveRestartIndex", 7)
        if replacement == 32:
            p.fault("list-small-replacement", "SetViewport", f=[0, 0, 1, 1, 0, 1])
            continue
        p.gx("SetViewport", f=[0, 0, 1, 1, 0, 1]), p.sum(OUT, 0x80), p.sum(LIST, 64)
        p.gx("GetCurrentDisplayList", OUT, OUT + 4), p.sum(OUT, 8)
        length = p.gx("EndDisplayList", new)
        p.sum(new, 512), p.gx("CallDisplayList", new, length), p.state()
        p.done("list-replacement")

    # Raw packets, valid and refused.
    p = Guest(context=True)
    for i, packet in enumerate([
        [0xC0016900, 0x103, 7], [0x80000000, 0xC0016900, 0x103, 8], [0xC0026800, 0x100, 1, 2],
        [0xC0036A00, 5, 1, 2, 3], [0xC0016C00, 33, 9], [0xC0016F00, 0, 0xFFFFFFFF], [0xC0036D00, 7, 1, 2, 3],
        [0xC0036E00, 3, 0x1292, 0xFFC00, 0x80000000], [0xC0001000, 0x55], [0xC0011000, 0x55, 0x66],
        [0xC0012D00, 0, 2], [0xC0002F00, 1], [0xC0004300, 0x100], [0xC0034300, 0x100, 1, 2, 3], [0xC0004600, 7],
    ]):
        q = p.fork()
        q.write(LIST, *packet), q.gx("CallDisplayList", LIST, 4 * len(packet)), q.state()
        cases.append((f"packet-{i}", q, (), 4_000_000, None))
    for i, packet in enumerate([
        [0], [0xC0016900, 0x103], [0xC0016900, 0xFFFF, 1], [0xC0016901, 0x103, 1], [0xC0006900, 0x103], [0x40000000, 1],
        [0xC0017700, 1, 2], [0xC001F000, 0x999, 1], [0xC002F100, 0, 17, 0], [0xC003F180, 0, 17, 0, 0],
        [0xC003F100, 3, 17, 0, 0], [0xC003F100, 0, 18, 0, 0], [0xC004F100, 0, 17, 0, 128, 1], [0xC004F100, 0, 17, 0, 1, 0],
        [0xC003F100, 0, 17, 1, 0], [0xC004F100, 0, 17, 1, 0, 9], [0xC0012D01, 0, 2], [0xC0016A00, 0x7FFFFFFF, 1],
    ]):
        q = p.fork()
        q.write(LIST, 0xC0016900, 0x103, 100 + i, *packet), q.gx("CallDisplayList", LIST, 12 + 4 * len(packet))
        cases.append((f"packet-refused-{i}", q, (), 4_000_000, None))


def contexts():
    p = Guest(context=True)
    p.state()
    p.gx("GetContextStateDisplayList", CTX, OUT, OUT + 4), p.sum(OUT, 8)
    p.gx("SetPrimitiveRestartIndex", 0x55), p.gx("SetAAMode", 1), p.state()
    p.gx("SetupContextStateEx", COPIED, 2), p.sum(COPIED, CONTEXT)
    p.gx("SetPrimitiveRestartIndex", 0x66), p.state(), p.sum(COPIED, CONTEXT)
    p.gx("SetContextState", CTX), p.gx("SetPointSize", f=[3, 4]), p.state(), p.sum(COPIED, CONTEXT)
    p.gx("SetContextState", 0), p.gx("SetPrimitiveRestartIndex", 0x77), p.state()
    p.gx("SetContextState", COPIED), p.state(), p.sum(COPIED, CONTEXT)
    p.write(CTX + 0x2C00 + 0x40C, 0x99), p.gx("SetContextState", CTX), p.state()
    p.gx("SetupContextStateEx", CTX, 3), p.state()
    p.gx("BeginDisplayListEx", LIST, 1024, 0), p.gx("SetContextState", COPIED)
    length = p.gx("EndDisplayList", LIST)
    p.sum(LIST, 1024), p.gx("CallDisplayList", LIST, length), p.gx("SetLineWidth", f=[9]), p.sum(COPIED, CONTEXT)
    p.write(LIST, 0xC0016900, 0x103, 5), p.gx("SetContextState", CTX), p.gx("CallDisplayList", LIST, 12), p.state()
    p.memory_fault("context-alignment", "SetupContextStateEx", CTX + 4, 0)
    p.memory_fault("context-end", "SetupContextStateEx", END - 0x1000, 0)
    p.fault("context-flags", "SetupContextStateEx", CTX, 4)
    p.fault("context-unknown", "SetContextState", LIST + 0x10000, kind=None)
    p.done("contexts")


def queries():
    q, other = OUT, OUT + 64
    for kind in range(4):
        p = Guest(context=True)
        p.fill(q - 8, 0x44, 0x100)
        p.gx("QueryBegin", kind, q), p.sum(q - 8, 0x100)
        p.gx("QueryGetOcclusionResult", q, OUT + 128)
        p.fault(f"query-{kind}-nested", "QueryBegin", kind, other)
        p.fault(f"query-{kind}-wrong", "QueryEnd", kind ^ 2, q)
        p.fault(f"query-{kind}-other", "QueryEnd", kind, other)
        p.gx("QueryEnd", kind, q), p.sum(q - 8, 0x100)
        p.gx("QueryGetOcclusionResult", q, OUT + 128), p.sum(q - 8, 0x100)
        pending = 1 << 63
        for i, v in [(7, kind + 1), (0, pending), (1, pending), (2, 1), (6, 2), (7, 0), (7, 4)]:
            row = [pending - 3, 5, 0, 0, 0, 0, 0, kind + 1]
            row[i] = v
            p.write(q, struct.pack("<8Q", *row)), p.gx("QueryGetOcclusionResult", q, OUT + 128), p.sum(OUT + 128, 8)
        p.memory_fault(f"query-{kind}-alignment", "QueryBegin", kind, q + 4)
        p.memory_fault(f"query-{kind}-result", "QueryGetOcclusionResult", q, OUT + 4)
        p.write(q, struct.pack("<8Q", *[0] * 7, (kind ^ 2) + 1))
        p.fault(f"query-{kind}-condition", "QueryBeginConditionalRender", kind, q, 1, 1)
        p.gx("BeginDisplayListEx", LIST, 128, 0), p.gx("QueryBeginConditionalRender", kind, q, 1, 1)
        length = p.gx("EndDisplayList", LIST)
        p.sum(LIST, 128), p.fault(f"query-{kind}-listed", "CallDisplayList", LIST, length)
        p.write(q, struct.pack("<8Q", *[0] * 7, kind + 1)), p.gx("CallDisplayList", LIST, length)
        p.gx("QueryEndConditionalRender"), p.fault(f"query-{kind}-unmatched", "QueryEndConditionalRender")
        p.gx("BeginDisplayListEx", LIST, 256, 0), p.gx("QueryBegin", kind, q), p.gx("QueryEnd", kind, q)
        length = p.gx("EndDisplayList", LIST)
        p.sum(LIST, 256), p.gx("CallDisplayList", LIST, length), p.sum(q, 64)
        p.done(f"query-{kind}")
    p = Guest()
    p.fault("query-kind", "QueryBegin", 4, OUT)


def streams():
    p = Guest(context=True)
    record, storage = RECORD, VIDEO + 0x1000
    for i in range(4):
        row = [48, storage, 16, 0, 0, 0, 0, OUT] if i % 2 == 0 else [0, 0, 16, 1 << 8, 4, 12, storage, OUT]
        p.write(record, *row), p.gx("SetStreamOutBuffer", i, record), p.state()
        p.gx("SetStreamOutContext", i, 12, 2), p.state()
        p.fault(f"stream-{i}-offset", "SetStreamOutContext", i, 13, 2)
        p.gx("SetStreamOutContext", i, END, 1), p.state()
        p.write(OUT, little(3))
        p.gx("BeginDisplayListEx", LIST, 256, 0), p.gx("SetStreamOutContext", i, record, 0)
        p.write(record + 28, OUT + 128), p.gx("SaveStreamOutContext", i, record)
        length = p.gx("EndDisplayList", LIST)
        p.sum(LIST, 256), p.fill(record, 0, 32), p.write(OUT, little(4)), p.fill(OUT + 128, 0x7A, 8)
        p.gx("CallDisplayList", LIST, length), p.sum(OUT + 128, 8), p.state()
        p.gx("SetStreamOutContext", i, 8, 2), p.gx("SetStreamOutBuffer", i, record), p.state()
    p.fault("stream-slot", "SetStreamOutBuffer", 4, record)
    p.fault("stream-mode", "SetStreamOutContext", 0, 0, 3)
    p.write(record, 48, storage + 4, 16, 0, 0, 0, 0, OUT), p.memory_fault("stream-alignment", "SetStreamOutBuffer", 0, record)
    p.write(record, 48, storage, 2052, 0, 0, 0, 0, OUT), p.fault("stream-stride", "SetStreamOutBuffer", 0, record, kind=None)
    p.done("streams")


def formats():
    p = Guest(False)
    for code in [*range(0x40), *range(0x80, 0x84), 0x41A, 0x431, 0x433, 0x434, 0x234, 0x81F, 0x80E, 0x823, 0x1000001A, 0x11A, 0x21A, 0xCBCB]:
        p.gx("GetSurfaceFormatBits", code), p.gx("SurfaceIsCompressed", code)
    p.done("format-queries")
    rng = random.Random(11)
    codes = [1, 5, 7, 0x1A, 0x41A, 0x1F, 0x31, 0x33, 0x431, 0x11, 0x80E, 0x823, 0x19, 0x20F]
    for n in range(12):
        p = Guest(False)
        for _ in range(20):
            aa = rng.choice([0, 0, 0, 1, 2, 3])
            dim = rng.choice([1, 1, 5, 2, 3, 0, 4]) if not aa else 1
            mips = 1 if aa else rng.randrange(1, 10)
            code, mode = rng.choice(codes), rng.choice([0, 1, 2, 4, 4, 7, 16])
            row = [dim, rng.randrange(1, 300), 1 if dim in (0, 4) else rng.randrange(1, 300),
                   6 if dim == 3 else rng.randrange(1, 9) if dim in (2, 5, 4) else 1, mips, code, aa, rng.choice([1, 2, 3, 4]) if code == 0x11 else rng.choice([1, 2, 3]),
                   0, 0xABCD, 0, 0xDEF0, mode, rng.randrange(8) << 8] + [0xFFFFFFFF] * 15
            p.write(RECORD, *row)
            q = p.fork()
            q.gx("CalcSurfaceSizeAndAlignment", RECORD), q.sum(RECORD, 0x74)
            q.gx("SetSurfaceSwizzle", RECORD, rng.randrange(256)), q.gx("GetSurfaceSwizzle", RECORD), q.sum(RECORD, 0x74)
            for level in range(min(mips, 3)):
                q.gx("GetSurfaceMipPitch", RECORD, level), q.gx("GetSurfaceMipSliceSize", RECORD, level)
                q.gx("GetSurfaceSwizzleOffset", RECORD, level)
            q.done(f"layout-{n}", limit=4_000_000, stop=None)
    p = Guest(False)
    for dim, w, h, d in [(0, 8193, 100, 100), (1, 1, 0, 4), (1, 17, 8193, 0), (2, 7, 3, 0), (3, 7, 3, 6), (4, 17, 0xFFFFFFFF, 2049),
                         (4, 17, 0, 0), (5, 17, 11, 2049), (6, 17, 0, 0xFFFFFFFF), (7, 17, 1, 0)]:
        q = p.fork()
        q.write(RECORD, dim, w, h, d, 8, 0x1A, 0, 1, *[0xABABABAB] * 4, *[0] * 22, *[0xCDCDCDCD] * 5)
        q.fault(f"extent-{dim}-{w}", "CalcSurfaceSizeAndAlignment", RECORD)
        q.fault(f"extent-texture-{dim}-{w}", "InitTextureRegs", RECORD)
    p.surface(RECORD, 32, 16, 0x1A, 4)
    p.fill(RECORD + 0x34, 0, 4)
    for i, value in [(0x1206, 0), (0, 0), (255, 0), (0x80, 0)]:
        p.gx("SetSurfaceSwizzle", RECORD, i), p.sum(RECORD, 0x74), p.gx("GetSurfaceSwizzle", RECORD)
    p.memory_fault("swizzle-alignment", "SetSurfaceSwizzle", RECORD + 1, 3)
    p.memory_fault("swizzle-end", "SetSurfaceSwizzle", END - 0x70, 3)
    p.fault("mip-pitch-level", "GetSurfaceMipPitch", RECORD, 1)
    p.done("swizzle")


def descriptors():
    p = Guest(context=True)
    for i, (w, h, code, mode, aa, options) in enumerate([
        (32, 16, 0x1A, 4, 0, {}), (32, 16, 0x41A, 4, 2, {}), (130, 70, 0x1F, 2, 0, dict(mips=3, mip_base=AUX)),
        (64, 64, 7, 4, 0, dict(dim=5, depth=8, view=(0, 2, 3))), (200, 100, 0x823, 4, 0, dict(swizzle=0x300)),
        (64, 64, 0x19, 1, 0, {}), (64, 64, 0x20F, 4, 1, {}), (33, 9, 1, 16, 0, {}),
    ]):
        p.surface(RECORD, w, h, code, mode, COLOUR, aa=aa, usage=2, **options)
        p.gx("CalcColorBufferAuxInfo", RECORD, OUT, OUT + 4), p.sum(OUT, 8)
        if aa:
            p.write(RECORD + 128, AUX), p.write(RECORD + 132, 0x10000)
        p.gx("InitColorBufferRegs", RECORD), p.sum(RECORD, 0x9C)
        if mode != 16:
            p.gx("SetColorBuffer", RECORD, i % 8), p.state()
    for i, (w, h, code, mode, aa) in enumerate([(32, 16, 0x11, 4, 0), (100, 70, 0x80E, 4, 2), (64, 64, 5, 4, 0), (65, 33, 0x81C, 2, 0)]):
        p.surface(RECORD, w, h, code, mode, DEPTH, aa=aa, usage=4, size=43)
        p.gx("CalcDepthBufferHiZInfo", RECORD, OUT, OUT + 4), p.sum(OUT, 8)
        p.gx("InitDepthBufferRegs", RECORD), p.sum(RECORD, 0xAC)
        p.write(RECORD + 128, AUX), p.write(RECORD + 132, 0x10000)
        p.gx("InitDepthBufferRegs", RECORD), p.gx("SetDepthBuffer", RECORD), p.state()
        p.gx("InitDepthBufferHiZEnable", RECORD, 0), p.sum(RECORD, 0xAC)
        p.gx("InitDepthBufferHiZEnable", RECORD, 1), p.sum(RECORD, 0xAC)
        p.gx("SetClearDepth", RECORD, f=[0.5]), p.gx("SetClearStencil", RECORD, 0x1234), p.sum(RECORD, 0xAC)
        p.gx("SetClearDepthStencil", RECORD, 0x43, f=[0.25]), p.sum(RECORD, 0xAC), p.state()
    p.fault("depth-not-finite", "SetClearDepth", RECORD, f=[float("inf")], kind=None)
    p.fault("colour-slot", "SetColorBuffer", RECORD, 8)
    p.fill(RECORD, 0, 0xAC), p.fault("colour-empty", "SetColorBuffer", RECORD, 0), p.fault("depth-empty", "SetDepthBuffer", RECORD)
    p.done("targets", limit=40_000_000)

    rng = random.Random(3)
    base = Guest(context=True)
    for unit in range(60):
        p = base.fork()
        code = rng.choice([1, 0x101, 7, 0x207, 0x1A, 0x41A, 0x21A, 0x1F, 0x820, 0x31, 0x431, 0x33, 0x234, 0x35, 0x823, 0x11, 0x80E, 0x81])
        dim = rng.choice([1, 5, 2, 3]) if code != 0x81 else 1
        mips = 1 if code == 0x81 else rng.randrange(1, 5)
        options = dict(dim=dim, depth=6 if dim == 3 else 4 if dim in (2, 5) else 1, mips=mips, layers=6 if dim == 3 else 4 if dim in (2, 5) else 1)
        p.texture(RECORD, rng.randrange(16, 200), rng.randrange(16, 200), code, rng.choice([0, 1, 2, 4, 16]), COLOUR, mip_base=DEPTH,
                  swizzle_map=struct.unpack(">I", bytes(rng.randrange(6) for _ in range(4)))[0], **options)
        p.sum(RECORD, 0x9C)
        for stage in STAGES:
            p.gx(f"Set{stage}Texture", RECORD, unit % 18)
        p.state(), p.gx("SetPixelTexture", 0, unit % 18), p.state()
        p.done(f"texture-{unit}", stop=None)
    p = Guest(context=True)
    p.texture(RECORD, 64, 64, 0x1A, 4, COLOUR), p.gx("SetPixelTexture", RECORD, 0)
    for i, (index, value) in enumerate([(30, 5), (15, 32), (33, 0x06010203), (31, 9), (32, 0), (5, 0x99), (12, 17), (6, 4)]):
        q = p.fork()
        q.write(RECORD + index * 4, value), q.fault(f"texture-field-{index}", "InitTextureRegs", RECORD, kind=None)
    p.fault("texture-unit", "SetPixelTexture", RECORD, 18)
    p.write(RECORD + 36, 0), p.fault("texture-address", "SetPixelTexture", RECORD, 0, kind=None)
    p.fill(RECORD, 0, 0x9C)
    for components in (0, 0x04050405, 0x05050505):
        p.write(RECORD + 0x84, components), p.fill(RECORD + 0x88, 0x55, 20), p.gx("InitTextureRegs", RECORD), p.sum(RECORD, 0x9C)
    p.fault("texture-empty", "SetPixelTexture", RECORD, 0)
    p.gx("SetPixelTexture", 0, 0), p.state(), p.done("texture-empty-preparation")


def bindings():
    p = Guest(context=True)
    s, a = RECORD, VIDEO + 0x10000
    p.gx("SetVerifyLevel", 1)
    for _ in range(2):
        p.gx("SetAttribBuffer", 3, 64, 12, a + 1), p.state()
    p.fault("attribute-slot", "SetAttribBuffer", 16, 1, 0, a), p.fault("attribute-stride", "SetAttribBuffer", 3, 1, 2048, a)
    p.memory_fault("attribute-end", "SetAttribBuffer", 3, 4, 0, END - 3)
    p.gx("SetAttribBuffer", 3, 0, 0, END), p.state()
    p.fill(s, 0xFFFFFFFF & 0xFF, 12)
    rng = random.Random(2)
    for _ in range(12):
        p.gx("InitSampler", s, rng.randrange(8), rng.randrange(2)), p.sum(s, 12)
        p.gx("InitSamplerBorderType", s, rng.randrange(4)), p.gx("InitSamplerClamping", s, *[rng.randrange(8) for _ in range(3)])
        p.gx("InitSamplerDepthCompare", s, rng.randrange(8)), p.sum(s, 12)
        p.gx("InitSamplerXYFilter", s, rng.randrange(2), rng.randrange(2), rng.randrange(5)), p.sum(s, 12)
        p.gx("InitSamplerZMFilter", s, rng.randrange(3), rng.randrange(3)), p.sum(s, 12)
        p.gx("InitSamplerLOD", s, f=[rng.uniform(-2, 9), rng.uniform(9, 20), rng.uniform(-40, 40)]), p.sum(s, 12)
    for name, args in [("InitSampler", [8, 0]), ("InitSampler", [0, 2]), ("InitSamplerBorderType", [4]), ("InitSamplerClamping", [8, 0, 0]),
                       ("InitSamplerDepthCompare", [8]), ("InitSamplerXYFilter", [0, 0, 5]), ("InitSamplerZMFilter", [3, 0])]:
        p.fault(f"sampler-{len(cases)}", name, s, *args, kind=None)
    p.fault("sampler-lod", "InitSamplerLOD", s, f=[float("nan"), 0, 0], kind=None)
    p.gx("InitSampler", s, 2, 1)
    for i, stage in enumerate(STAGES):
        block, sampler, border = f"Set{stage}UniformBlock", f"Set{stage}Sampler", f"Set{stage}SamplerBorderColor"
        at = a + 0x400 * i
        p.gx(block, 15, 260, at), p.gx(block, i, 65536, a), p.state()
        p.memory_fault(f"block-{i}-alignment", block, 15, 260, at + 4), p.fault(f"block-{i}-size", block, 15, 65537, at)
        p.fault(f"block-{i}-slot", block, 16, 1, at), p.memory_fault(f"block-{i}-end", block, 15, 260, END - 256)
        p.gx("BeginDisplayListEx", LIST, 256, 0), p.gx(border, 17, f=[i, 0.5, 1, 0]), p.gx(sampler, s, 17), p.gx(block, 3, 64, at)
        length = p.gx("EndDisplayList", LIST)
        p.sum(LIST, 256), p.gx("CallDisplayList", LIST, length), p.state()
        p.fault(f"sampler-{i}-unit", sampler, 0, 18), p.fault(f"border-{i}-unit", border, 18, f=[0, 0, 0, 0])
        p.gx(sampler, 0, 17), p.gx(block, 15, 260, 0), p.gx(block, 15, 0, END), p.state()
    p.fill(s, 0, 12), p.fault("sampler-empty", "SetPixelSampler", s, 3, kind=None)
    for i, name in enumerate(["SetPixelUniformReg", "SetVertexUniformReg"]):
        p.write(s, bits(1), bits(2), bits(3), bits(4))
        p.gx("BeginDisplayListEx", LIST, 256, 1), p.gx(name, 0x38003, 2, s), p.gx(name, 1024, 0, END), p.gx(name, 0, 4, s)
        length = p.gx("EndDisplayList", LIST)
        p.sum(LIST, 256), p.gx("CallDisplayList", LIST, length), p.state()
        p.fault(f"constant-{i}-range", name, 1023, 2, s), p.fault(f"constant-{i}-bits", name, 0x8000, 1, s)
        p.fault(f"constant-{i}-loop", name, 32 << 16, 1, s), p.memory_fault(f"constant-{i}-alignment", name, 0, 1, s + 1)
    p.done("bindings", limit=40_000_000)


def buffers():
    d, user = RECORD, VIDEO + 0x20000
    p = Guest()
    p.write(d, 0x10, 12, 7, 0)
    for flags in (0x10, 0x50, 0x20, 0x40, 0x80, 0x100, 0x200, 0x400, 0x20000, 0):
        p.fault(f"buffer-alignment-{flags:x}", "RGetBufferAlignment", flags, kind=None)
    p.gx("RGetBufferAllocationSize", d), p.fill(user, 0xAA, 256)
    p.gx("RCreateBufferUserMemory", d, user, 83), p.sum(d, 16)
    p.gx("RCreateBufferUserMemory", d, user, 84), p.sum(d, 16), p.sum(user, 256)
    p.gx("RLockBufferEx", d, 1 << 22), p.sum(d, 16), p.gx("RLockBufferEx", d, 0)
    p.fault("buffer-destroy-locked", "RDestroyBufferEx", d, 0)
    p.gx("RUnlockBufferEx", d, 0), p.fault("buffer-unlock-twice", "RUnlockBufferEx", d, 0), p.sum(d, 16)
    p.gx("RLockBufferEx", d, 0), p.fault("buffer-attribute-locked", "RSetAttributeBuffer", d, 3, 12, 12)
    p.fault("attribute-locked", "SetAttribBuffer", 3, 64, 12, user + 12), p.gx("RUnlockBufferEx", d, 0)
    p.gx("RSetAttributeBuffer", d, 3, 12, 12), p.fault("buffer-attribute-end", "RSetAttributeBuffer", d, 3, 12, 85)
    p.gx("RSetAttributeBuffer", d, 3, 0, 84), p.gx("RInvalidateBuffer", d, 0), p.gx("RInvalidateBuffer", d, 1 << 30)
    p.write(d + 64, 0x10, 12, 7, 0), p.memory_fault("buffer-user-end", "RCreateBufferUserMemory", d + 64, END - 64, 84)
    p.write(d + 32, 0x20, 4, 3, 0), p.gx("RCreateBufferUserMemory", d + 32, user + 256, 12)
    p.write(d + 8, 8), p.fault("buffer-edited", "RDestroyBufferEx", d, 0, kind=None), p.write(d + 8, 7)
    p.gx("RDestroyBufferEx", d, 1 << 23), p.sum(d, 48), p.gx("RDestroyBufferEx", d, 0), p.sum(user, 256)
    for status in (1 << 22, 1 << 29, 1 << 30):
        p.write(d, 0x10 | status, 12, 7, 0)
        p.fault(f"buffer-forged-{status:x}", "RDestroyBufferEx", d, 0), p.gx("RCreateBufferUserMemory", d, user, 84), p.sum(d, 16)
    p.gx("Shutdown"), p.sum(d, 48)
    p.done("buffers")


def apertures():
    p = Guest(False)
    p.surface(RECORD, 32, 16, 0x1A, 4, COLOUR)
    p.fault("aperture-before-init", "AllocateTilingApertureEx", RECORD, 0, 0, 0, OUT, OUT + 4, kind=None)
    p.write(DATA, 1, POOL, 2, 0x2000, 0), p.gx("Init", DATA)
    for n, (w, h, code, mode, options) in enumerate([
        (32, 16, 0x1A, 4, {}), (69, 35, 7, 4, dict(swizzle=0x500)), (69, 35, 1, 2, {}), (40, 24, 0x31, 4, {}), (9, 5, 0x31, 16, {}),
        (64, 64, 0x33, 4, dict(mips=3, mip_base=DEPTH)), (16, 16, 0x1F, 1, {}), (16, 8, 0x81, 16, {}), (33, 17, 0x823, 4, {}),
        (20, 20, 0x1A, 4, dict(dim=5, depth=4)),
    ]):
        q = p.fork()
        q.fill(COLOUR, 0, 0x4000)
        q.surface(RECORD, w, h, code, mode, COLOUR, **options)
        q.write(COLOUR, bytes(range(256)) * 4)
        q.write(COLOUR + 0x800, bytes(range(255, -1, -1)) * 2)
        level, layer = (1, 0) if "mips" in options else (0, 2) if "dim" in options else (0, 0)
        for endian in range(4):
            handle = q.gx("AllocateTilingApertureEx", RECORD, level, layer, endian, OUT, OUT + 4)
            q.sum(OUT, 8)
            base = q.peek(OUT + 4)
            q.sum(base, 48 if mode == 16 and code == 0x31 else 192 if mode == 16 else 256), q.write(base, bytes(range(7, 55))), q.write(base + 17, b"\x55"), q.sum(COLOUR, 0x4000), q.sum(DEPTH, 0x400)
            q.gx("FreeTilingAperture", q.peek(OUT))
            del handle
        q.fault(f"aperture-freed-{n}", "FreeTilingAperture", q.peek(OUT))
        q.done(f"aperture-{n}", limit=40_000_000, stop=None)
    for i, args in enumerate([(1, 0, 0), (0, 1, 0), (0, 0, 4)]):
        p.fault(f"aperture-refused-{i}", "AllocateTilingApertureEx", RECORD, *args, OUT, OUT + 4, kind=None)
    p.memory_fault("aperture-outputs", "AllocateTilingApertureEx", RECORD, 0, 0, 0, END, OUT + 4)
    p.write(RECORD + 28, 4), p.fault("aperture-depth", "AllocateTilingApertureEx", RECORD, 0, 0, 0, OUT, OUT + 4, kind=None)


def clears():
    c, d, s = RECORD, RECORD + 0x100, RECORD + 0x200
    p = Guest(context=True)
    p.surface(c, 32, 16, 0x1A, 4, COLOUR, usage=2), p.surface(d, 32, 16, 0x11, 4, DEPTH, usage=4, size=43)
    p.write(d + 124, 1, AUX, 2048)
    p.gx("InitColorBufferRegs", c), p.gx("InitDepthBufferRegs", d), p.gx("SetColorBuffer", c, 3), p.gx("SetDepthBuffer", d)
    q = p.fork()
    q.fill(s, 0, 0xAC), q.gx("ClearColor", s, f=[0.5, 1, 1, 1]), q.gx("ClearDepthStencilEx", s, 0x142, 3, f=[0.5]), q.state()
    q.gx("BeginDisplayListEx", LIST, 512, 0), q.gx("ClearColor", s, f=[0.5, 1, 1, 1]), q.gx("ClearDepthStencilEx", s, 7, 3, f=[0.25])
    length = q.gx("EndDisplayList", LIST)
    q.sum(LIST, 512), q.gx("CallDisplayList", LIST, length), q.state()
    for i, offset in enumerate([368, 180 + 8 + 42 * 4, 8 + 38 * 4]):
        r = q.fork()
        r.write(LIST + offset, 4), r.fault(f"clear-list-edited-{i}", "CallDisplayList", LIST, length, kind=None)
    q.fault("clear-flags", "ClearDepthStencilEx", s, 0, 4, f=[1]), q.fault("clear-pair-empty", "ClearBuffersEx", s, d, 0, 3, f=[0, 0, 0, 0, 1])
    q.fault("clear-pair-depth-empty", "ClearBuffersEx", c, s, 0, 3, f=[0, 0, 0, 0, 1])
    q.done("clear-empty")
    p.gx("ClearBuffersEx", c, d, 0x42, 3, f=[1, 0.5, 0, 1, 1]), p.sum(COLOUR, 4096), p.sum(DEPTH, 4096), p.sum(AUX, 2048), p.state()
    p.fill(AUX, 0, 8), p.gx("ExpandDepthBuffer", d), p.sum(AUX, 2048)
    p.gx("InitDepthBufferHiZEnable", d, 0), p.fill(AUX, 0xAA, 8), p.gx("ExpandDepthBuffer", d), p.sum(AUX, 2048)
    p.surface(s, 32, 16, 0x80E, 16, COLOUR + 0x8000)
    p.gx("ConvertDepthBufferToTextureSurface", d, s, 0, 0), p.sum(COLOUR + 0x8000, 4096)
    p.gx("ClearDepthStencilEx", d, 0xFF, 1, f=[0]), p.sum(DEPTH, 4096), p.gx("ClearDepthStencilEx", d, 7, 2, f=[0]), p.sum(DEPTH, 4096)
    p.gx("ClearBuffersEx", c, 0, 42, 0, f=[0, 0, 1, 0, 0.25]), p.sum(COLOUR, 4096)
    p.write(d + 0x24, END), p.memory_fault("clear-depth-end", "ClearBuffersEx", c, d, 8, 3, f=[0, 0, 1, 0, 0.25])
    p.done("clears")
    for n, (code, aa, usage) in enumerate([(1, 0, 2), (0x101, 0, 2), (0x201, 0, 2), (7, 0, 2), (8, 0, 2), (0x0B, 0, 2), (0x0F, 0, 2), (0x80E, 0, 2),
                                           (0x41A, 2, 2), (0x21A, 0, 2), (0x19, 1, 2), (0x81F, 0, 2), (0x820, 0, 2), (0x823, 3, 2), (0x816, 0, 2)]):
        p = Guest()
        p.surface(c, 45, 27, code, 4, COLOUR, aa=aa, usage=usage)
        p.write(c + 128, AUX), p.write(c + 132, 0x10000)
        p.gx("InitColorBufferRegs", c), p.gx("ClearColor", c, f=[0.3, 0.7, 1.5, -0.25]), p.sum(COLOUR, 0x8000), p.sum(AUX, 0x4000)
        p.done(f"clear-format-{n}", stop=None)


def copies():
    s, d = RECORD, RECORD + 0x100
    pattern = bytes((i * 197 ^ i >> 7) & 255 for i in range(0x2000))
    for n, (w, h, code, target, mode, to, options) in enumerate([
        (65, 67, 0x1A, 0x1A, 4, 16, {}), (65, 33, 0x31, 0x31, 4, 1, {}), (40, 40, 0x1A, 0x41A, 2, 4, {}), (64, 32, 0x31, 0x0F, 4, 4, {}),
        (33, 9, 7, 7, 16, 4, {}), (32, 32, 0x1A, 0x0E, 4, 16, {}), (30, 30, 0x1F, 0x1F, 4, 2, {}), (32, 32, 0x11, 0x80E, 4, 16, {}),
        (64, 64, 0x1A, 0x1A, 4, 4, dict(mips=3)), (24, 24, 0x823, 0x823, 4, 16, {}), (16, 8, 1, 1, 0, 16, {}),
    ]):
        p = Guest()
        p.write(COLOUR, pattern), p.write(DEPTH, pattern[::-1])
        p.surface(s, w, h, code, mode, COLOUR, mip_base=DEPTH, usage=4 if code == 0x11 else 1, **options)
        level = 1 if options else 0
        p.surface(d, w >> level, h >> level, target, to, AUX)
        p.gx("CopySurface", s, level, 0, d, 0, 0), p.sum(AUX, 0x8000)
        p.fault(f"copy-level-{n}", "CopySurface", s, 5, 0, d, 0, 0, kind=None)
        p.done(f"copy-{n}", stop=None)
    p = Guest()
    p.surface(s, 8, 1, 1, 16, COLOUR), p.surface(d, 8, 1, 1, 16, COLOUR + 1)
    p.write(COLOUR, bytes(range(1, 13))), p.gx("CopySurface", s, 0, 0, d, 0, 0), p.sum(COLOUR, 12)
    for n, (code, target, aa) in enumerate([(0x1A, 0x1A, 2), (0x1A, 0x41A, 2), (0x41A, 0x1A, 1), (0x81F, 0x81F, 3), (0x823, 0x823, 2), (0x19, 0x1A, 1)]):
        q = p.fork()
        q.write(COLOUR, struct.pack(">512f", *[(i % 9) / 8 for i in range(512)]) if code == 0x823 else pattern[:2048])
        q.surface(s, 20, 12, code, 4, COLOUR, aa=aa, usage=2), q.write(s + 128, AUX), q.write(s + 132, 0x10000), q.gx("InitColorBufferRegs", s)
        q.fill(AUX, 0xA0, 0x4000), q.gx("ExpandAAColorBuffer", s), q.sum(AUX, 0x4000)
        q.surface(d, 20, 12, target, 16, DEPTH), q.gx("ResolveAAColorBuffer", s, d, 0, 0), q.sum(DEPTH, 0x4000)
        q.done(f"resolve-{n}", stop=None)
    p.fault("resolve-single", "ResolveAAColorBuffer", s, d, 0, 0, kind=None)
    p.done("copy-overlap")


def programs():
    d, a, b, loops = RECORD, VIDEO + 0x10000, VIDEO + 0x20000, DATA + 0x800
    vertex, pixel, geometry, compute = [0] * 77, [0] * 58, [0] * 44, [0] * 26
    vertex[2:5] = 6, 1, 0x13121110
    vertex[16:20] = 3, 7, 3, 5
    vertex[49], vertex[52:55] = 11, [16, a + 0x400, 0]
    vertex[68:73] = 1, 16, 20, 24, 28
    pixel[:4] = 2, 2, 0x11, 5
    pixel[37], pixel[41:44] = 15, [16, b, 0]
    pixel[38] = 1
    geometry[:7] = 0x1234, 2, 0x1A, 0x30000, 0x3456, 4, 14
    geometry[7:10], geometry[18:24] = [2, 0x03020100, 0x07060504], [5, 0x108, b, 0x20, 0, 2]
    geometry[34], geometry[36:40], geometry[40:44] = 12, [4, 8, 12, 16], [0x80, 1, 0x220, a]
    compute[12:14], compute[24:29] = [16, b], [8, 4, 2, 0, 1]
    p = Guest(context=True)
    p.write(d, *vertex), p.gx("GetVertexShaderGPRs", d), p.gx("GetVertexShaderStackEntries", d), p.gx("SetVertexShader", d), p.state()
    p.write(d, *pixel), p.gx("GetPixelShaderGPRs", d), p.gx("GetPixelShaderStackEntries", d), p.gx("SetPixelShader", d), p.state()
    p.fault("compute-mode", "SetComputeShader", d)
    for mode in ([2, 20, 32, 19, 16, 18, 8], [1, 48, 64, 0, 0, 200, 192], [0, 48, 64, 0, 0, 200, 192], [3, 0, 0, 0, 0, 0, 0], [2, 0, 0, 0, 0, 0, 0]):
        p.gx("SetShaderModeEx", *mode), p.state()
    p.fault("mode-gprs", "SetShaderModeEx", 0, 256, 64, 0, 0, 200, 192), p.fault("mode-stack", "SetShaderModeEx", 0, 48, 64, 0, 4096, 200, 192)
    p.fault("mode-kind", "SetShaderModeEx", 4, 48, 64, 0, 0, 200, 192, kind=None)
    p.write(d, *geometry), p.gx("GetGeometryShaderGPRs", d), p.gx("GetGeometryShaderStackEntries", d)
    p.gx("SetGeometryShader", d), p.state()
    q = p.fork()
    q.write(d + 0xA8, 0x21F), q.fault("geometry-copy-size", "SetGeometryShader", d)
    p.write(d, *vertex), p.write(d + 0xD8, 2), p.gx("SetVertexShader", d), p.state()
    p.gx("SetShaderModeEx", 3, 0, 0, 0, 0, 0, 0)
    p.write(d, *compute), p.gx("SetComputeShader", d), p.state()
    p.fault("program-end", "SetPixelShader", END - 16, kind="service_memory")
    p.gx("CalcGeometryShaderInputRingBufferSize", 4), p.gx("CalcGeometryShaderOutputRingBufferSize", 9)
    p.gx("SetGeometryShaderInputRingBuffer", a, 65536), p.gx("SetGeometryShaderOutputRingBuffer", b, 256), p.state()
    p.fault("ring-overlap", "SetGeometryShaderOutputRingBuffer", a + 0xFF00, 512, kind=None)
    p.fault("ring-size", "SetGeometryShaderInputRingBuffer", a, 255), p.memory_fault("ring-end", "SetGeometryShaderInputRingBuffer", END - 256, 512)
    p.gx("SetGeometryShaderInputRingBuffer", 1, 0), p.state()
    for setter, record, size in [("SetVertexShader", vertex, 0x134), ("SetPixelShader", pixel, 0xE8), ("SetGeometryShader", geometry, 0xB0)]:
        q = p.fork()
        for shift in range(4):
            q.write(d, b"\x99" * shift + words(*record) + b"\x99" * 8)
            q.gx("BeginDisplayListEx", LIST, 1024, 0), q.gx(setter, d + shift)
            length = q.gx("EndDisplayList", LIST)
            q.sum(LIST, 1024), q.gx("CallDisplayList", LIST, length), q.state()
        q.done(f"program-{setter}")
    for kind, index, record in [(1, 0x225, vertex), (2, 0x216, vertex), (2, 0x220, vertex), (3, 0x216, geometry), (4, 0x21B, geometry), (5, 0x210, pixel)]:
        q = p.fork()
        row = record[:]
        if index == 0x220:
            row[54] = 2
        if kind == 1:
            row[2:4] = 16, b
        allocation = 0 if kind in (3, 4) else 0x100000
        q.write(d, *row), q.write(LIST, 0xDEADBEEF, 0xC0066900 if kind == 5 else 0xC0056900, index, a >> 8, 2, allocation, allocation, 0x321, 0xF, 0xABCD)
        for alternative in range(7):
            q.fault(f"patch-{kind}-{index:x}-{alternative}", "PatchDisplayList", LIST, alternative, 4, d, kind=None)
        q.fault(f"patch-{kind}-{index:x}-offset", "PatchDisplayList", LIST, kind, 6, d, kind=None)
    p.done("programs", limit=40_000_000)

    p = Guest(context=True)
    p.gx("CalcFetchShaderSizeEx", 1, 0, 0), p.gx("CalcFetchShaderSizeEx", 7, 0, 0), p.gx("CalcFetchShaderSizeEx", 16, 1, 2)
    p.write(loops, 3, 0, 0, 0x80D, 0, 0, 0x00010405, 3, 4, 1, 8, 0x80A, 0, 0, 0x00010203, 2)
    p.fill(a, 0x11, 512), p.gx("InitFetchShaderEx", d, a, 2, loops, 0, 0), p.sum(d, 32), p.sum(a, 512)
    p.gx("SetFetchShader", d), p.state()
    p.memory_fault("fetch-alignment", "InitFetchShaderEx", d, a + 4, 2, loops, 0, 0)
    p.done("fetch")


def events():
    p = Guest()
    seen = OUT + 0x100
    handler = p.recorder(seen)
    p.fill(seen, 0, 256)
    for slot in (0, 1):
        p.gx("SetDRCConnectCallback", slot, handler), p.gx("WaitForVsync"), p.gx("SetDRCConnectCallback", slot, 0)
    p.memory_fault("callback-data", "SetDRCConnectCallback", 0, DATA), p.memory_fault("callback-odd", "SetEventCallback", 3, handler + 1, 0)
    p.fault("callback-kind", "SetEventCallback", 5, handler, 0, kind=None)
    for kind in range(4):
        p.gx("SetEventCallback", kind, handler, 0x700 + kind)
    p.gx("SubmitUserTimeStamp", OUT, 0xDEAD, 0x01234567, 0x89ABCDEF, 2, 1), p.sum(OUT, 8)
    p.gx("SubmitUserTimeStamp", OUT, 0xDEAD, 0, 1, 0, 1), p.gx("SubmitUserTimeStamp", OUT, 0, 0, 37, 1, 0), p.sum(OUT, 8)
    p.memory_fault("stamp-alignment", "SubmitUserTimeStamp", OUT + 4, 0, 0, 1, 0, 0), p.fault("stamp-pipe", "SubmitUserTimeStamp", OUT, 0, 0, 1, 3, 0, kind=None)
    p.gx("WaitForVsync"), p.gx("SwapScanBuffers"), p.gx("Flush"), p.gx("WaitForVsync"), p.gx("WaitForVsync"), p.sum(seen, 256)
    p.gx("SampleTopGPUCycle", OUT), p.gx("SampleBottomGPUCycle", OUT + 8), p.sum(OUT, 16)
    for value in ((0, 27_500_000), (0, 550_000_000), (0xFFFFFFFF, 0xFFFFFFFF), (0x12345, 0x6789ABCD)):
        p.gx("GPUTimeToCPUTime", *value), p.low()
    p.gx("GetSwapStatus", OUT, OUT + 4, OUT + 8, OUT + 16), p.sum(OUT, 24)
    p.write(OUT, 0x1234), p.gx("SetGPUFence", OUT, 0xFF, 2, 0x34), p.gx("DrawDone")
    p.memory_fault("fence-alignment", "SetGPUFence", OUT + 2, 0xFF, 2, 0x34)
    p.gx("SetGPUFence", OUT, 0xFF, 2, 0x45), p.gx("Flush"), p.gx("GetLastSubmittedTimeStamp"), p.low()
    p.gx("GetRetiredTimeStamp"), p.low()
    p.write(OUT + 4, 0x2345), p.gx("DMAECopyMem", OUT, OUT + 4, 1, 0), p.gx("GetRetiredTimeStamp"), p.low()
    p.gx("DrawDone"), p.gx("Shutdown"), p.sum(seen, 256)
    p.done("events", limit=PERIOD * 40)
    for name in ("DrawDone", "Shutdown", "WaitTimeStamp"):
        p = Guest()
        p.write(OUT, 0), p.gx("SetGPUFence", OUT, 1, 2, 1), p.gx("Flush")
        p.fault(f"fence-never-{name}", name, 0, 1, kind=None, limit=20_000_000_000)
    for op in range(9):
        p = Guest()
        p.write(OUT, 5), p.gx("SetGPUFence", OUT, 7, op, 5), p.gx("Flush"), p.gx("GetRetiredTimeStamp"), p.low()
        p.done(f"fence-op-{op}", stop=None)


def display():
    p = Guest(False)
    for name, modes in [("CalcTVSize", 6), ("CalcDRCSize", 3)]:
        for mode in range(modes):
            for count in (1, 2, 3):
                p.fill(OUT - 4, 0x55, 16), p.gx(name, mode, 0x41A, count, OUT, OUT + 4), p.sum(OUT - 4, 16)
        p.gx(name, 0, 0xFFFFFFFF, 0, OUT, 0)
        p.fault(f"{name}-alias", name, 1, 0x1A, 1, OUT, OUT), p.fault(f"{name}-count", name, 1, 0x1A, 4, OUT, 0)
        p.fault(f"{name}-mode", name, modes, 0x1A, 1, OUT, 0), p.memory_fault(f"{name}-output", name, 1, 0x1A, 1, OUT, END)
    p.done("scan-sizes")
    tv, pad, record, pixels = VIDEO + 0x1000000, VIDEO + 0x2000000, RECORD, DATA + 0x4000
    p = Guest()
    p.gx("SetTVBuffer", tv, 0x708000, 3, 0x1A, 2), p.gx("SetDRCBuffer", pad, 0x32A000, 1, 0x41A, 2)
    for bit in (1, 4):
        p.gx("GetCurrentScanBuffer", bit, OUT), p.sum(OUT, 0x9C)
    p.fault("scan-bit", "GetCurrentScanBuffer", 3, OUT), p.fault("scan-second", "GetCurrentScanBuffer", 8, OUT)
    p.fault("scan-short", "SetTVBuffer", pad, 0x12C000, 1, 0x1A, 1, kind=None), p.memory_fault("scan-alignment", "SetDRCBuffer", pad + 4, 0x195000, 1, 0x1A, 1)
    p.fault("scan-size", "SetDRCBuffer", pad, 0x194FFF, 1, 0x1A, 1), p.fault("scan-mark", "MarkScanBufferCopied", 0)
    p.gx("SetTVEnable", 1), p.gx("SetDRCEnable", 1), p.fill(OUT, 0x5A, 0x9C), p.gx("GetLastFrame", 1, OUT), p.sum(OUT, 0x9C)
    p.surface(record, 2, 2, 0x1A, 16, pixels, usage=2), p.gx("InitColorBufferRegs", record)
    p.write(pixels, bytes([255, 0, 0, 0, 0, 0, 255, 230, 0, 255, 0, 0, 9, 8, 7, 6]))
    p.fault("scan-copy-bits", "CopyColorBufferToScanBuffer", record, 9)
    p.gx("CopyColorBufferToScanBuffer", record, 1), p.sum(tv, 0x10000)
    p.write(pad, bytes([0, 255, 0, 5])), p.gx("MarkScanBufferCopied", 4), p.gx("SwapScanBuffers")
    p.gx("GetSwapStatus", OUT, OUT + 4, OUT + 8, OUT + 16), p.sum(OUT, 24)
    p.gx("WaitForFreeScanBuffer"), p.gx("GetSwapStatus", OUT, OUT + 4, OUT + 8, OUT + 16), p.sum(OUT, 24)
    for bit in (1, 4):
        p.gx("GetCurrentScanBuffer", bit, OUT), p.sum(OUT, 0x9C)
    p.gx("SetSwapInterval", 2), p.gx("GetSwapInterval"), p.fault("swap-interval", "SetSwapInterval", 0xFFFFFFFF, kind=None)
    p.gx("SetTVScale", 640, 360), p.gx("SetDRCScale", 854, 480), p.gx("SetTVGamma", f=[2]), p.gx("SetDRCGamma", f=[0.5])
    p.fault("gamma", "SetTVGamma", f=[0], kind=None), p.fault("scale", "SetTVScale", 5000, 0, kind=None)
    for i in range(6):
        p.write(pixels, bytes([64 + i, 0, 0, 255, 0, 0, 255, 255]))
        p.gx("CopyColorBufferToScanBuffer", record, 5 if i % 2 else 4), p.gx("SwapScanBuffers"), p.gx("Flush")
        p.gx("GetSwapStatus", OUT, OUT + 4, OUT + 8, OUT + 16), p.sum(OUT, 24)
        if i % 3 == 2:
            p.gx("WaitForVsync")
        if i == 3:
            p.gx("SetSwapInterval", 1)
    p.gx("SetTVEnable", 0), p.gx("DrawDone"), p.gx("WaitForVsync"), p.gx("WaitForVsync"), p.sum(tv, 0x10000), p.sum(pad, 0x10000)
    p.gx("GetSwapStatus", 0, 0, 0, OUT), p.sum(OUT, 8), p.gx("SetSwapInterval", 0), p.gx("SwapScanBuffers"), p.gx("DrawDone")
    p.gx("SetDRCBuffer", 0, 0, 0, 0xFFFFFFFF, 0), p.fault("scan-removed", "GetCurrentScanBuffer", 4, OUT, limit=PERIOD * 60)
    p.done("display", limit=PERIOD * 60)
    p = Guest()
    p.gx("SetTVEnable", 1), p.gx("SetTVBuffer", tv, 0x708000, 3, 0x1A, 2)
    for i in range(3):
        p.gx("CopyColorBufferToScanBuffer", 0, 1) if i > 5 else p.gx("MarkScanBufferCopied", 1)
        p.gx("SwapScanBuffers")
    p.write(OUT, 0), p.gx("SetGPUFence", OUT, 1, 2, 1), p.gx("SwapScanBuffers")
    p.fault("swap-stalled", "WaitForFreeScanBuffer", kind=None, limit=20_000_000_000)


GROUPS = [dma, session, controls, lists, contexts, queries, streams, formats, descriptors, bindings, buffers, apertures, clears, copies,
          programs, events, display]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--original", type=Path, required=True)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/wii-u")
    parser.add_argument("--only", default="")
    parser.add_argument("--prefix", type=int, help="stop the selected program after this many calls")
    args = parser.parse_args()
    for group in GROUPS:
        group()
    unused = sorted({n for n in SLOTS if n.startswith(("GX2", "DMAE"))} - used)
    chosen, names = [], {}
    for label, p, ranges, limit, stop in cases:
        names[label] = names.get(label, 0) + 1
        label += f"~{names[label]}" if names[label] > 1 else ""
        if args.only not in label:
            continue
        if args.prefix is not None:
            _, code, p.steps = p.marks[args.prefix]
            p.code, stop = p.code[:code], None
        chosen.append((label, p.image(*ranges), limit, stop))
    print("Services without a program here:", ", ".join(unused) or "none")
    sys.exit(0 if compare(args.exe.resolve(), args.original.resolve(), chosen) else 1)
