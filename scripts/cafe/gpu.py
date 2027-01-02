"""Draw the synthetic scenes of shaders.py in software and on the GPU, and compare what is shown with a tolerance."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import random
import subprocess
import sys
import tempfile

import arithmetic
import graphics
import program
from graphics import OUT, ROOT, VIDEO, PERIOD, cases
import shaders
from shaders import Scene
from program import DATA

SCREEN = VIDEO + 0x1000000
SHOWN = DATA + 0x2000
WIDTH, HEIGHT = 640, 480


def show(p):
    """Put each target on the screen."""
    for slot in range(len(p.formats)):
        p.gx("CopyColorBufferToScanBuffer", SHOWN + 0x100 * slot, 1), p.gx("SwapScanBuffers"), p.gx("DrawDone"), p.gx("WaitForVsync")
        p.frames.append(p.formats[slot])


def target(self, slot, form, mode=4, aa=0):
    aa = 0 if getattr(self, "tame", False) else aa
    if slot == 0:
        self.formats, self.frames = [], []
        self.gx("CalcTVSize", 1, 0x1A, 2, OUT, OUT + 4), self.gx("SetTVBuffer", SCREEN, self.peek(OUT), 1, 0x1A, 2), self.gx("SetTVEnable", 1)
    original(self, slot, form, mode, aa)
    # The renderer looks at invalidated memory again, but a hash cannot show the same bytes twice.
    image = graphics.COLOUR + 0x20000 * slot
    self.fill(image, 0x33 * slot + 0x11 * len(self.formats), 0x10000), self.gx("Invalidate", 0x40, image, 0x10000)
    at = SHOWN + 0x100 * slot
    self.surface(at, self.width, self.height, form, mode, graphics.COLOUR + 0x20000 * slot, aa=aa, usage=2)
    if aa:
        self.write(at + 128, graphics.AUX + 0x10000 * slot, 0x10000)
    self.gx("InitColorBufferRegs", at)
    self.formats.append(form)


def shown(self, *draws):
    self.gx("QueryBegin", 0, shaders.QUERY)
    for name, *args in draws:
        self.gx(name, *args)
    self.gx("QueryEnd", 0, shaders.QUERY)
    show(self)


# A count of primitives would keep the draws in software, and a digest of memory shows small differences as large ones.
original, Scene.target, Scene.shown = Scene.target, target, shown
Scene.begin = Scene.end = lambda self, kind=0: None
Scene.look = lambda self: None


def tame():
    """Keep most random states to those that the GPU draws. One scene in five stays as it is."""
    call, pixel, begin, write = Scene.gx, Scene.pixel, Scene.__init__, Scene.write

    def init(self, width=16, height=12, form=0x1A, mode=4, aa=0, *rest, **named):
        seed = rest[1] if len(rest) > 1 else named.get("seed", 0)
        self.tame = len(rest) > 2 and seed % 5 != 0
        begin(self, width, height, form, mode, 0 if self.tame else aa, *rest, **named)

    def gx(self, name, *args, **named):
        if getattr(self, "tame", False):
            args = list(args)
            if name == "SetPointSize": named["f"] = [named["f"][0]] * 2
            if name == "SetLineWidth": named["f"] = [1]
            if name == "SetPolygonControl": args[3], args[7] = 0, args[6]
            if name == "SetPolygonOffset": named["f"] = [*named["f"][:2], *named["f"][:2], named["f"][4]]
            if name == "SetColorControl": args[0] = 0xCC
            if name == "DrawEx":
                # Each picks its own pixels for a thin line, a crossed quad has one face in software, and
                # the fourth corner of a rectangle in perspective is a guess.
                args[0] = {2: 4, 3: 5, 17: 4, 18: 6, 19: 4, 20: 6}.get(args[0], args[0])
        return call(self, name, *args, **named)

    def shader(self, *code, inputs=(), **named):
        if getattr(self, "tame", False):
            inputs = [v & ~255 | 7 + i for i, v in enumerate(inputs)]
        return pixel(self, *code, inputs=inputs, **named)

    def store(self, address, *values):
        # Corners behind the viewer: a clipped edge has other values without perspective.
        if getattr(self, "tame", False) and address == shaders.CORNERS and len(values) == 64 * 16:
            values = [v ^ 1 << 31 if values[i // 16 * 16 + 3] >> 31 and i % 16 < 4 else v for i, v in enumerate(values)]
        return write(self, address, *values)

    Scene.__init__, Scene.gx, Scene.pixel, Scene.write = init, gx, shader, store


def streamed():
    """Write vertices with nothing drawn, then draw what was written."""
    for name, passes, again in (
            ("triangles", [("DrawEx", 4, 9, 4, 1)], ("DrawEx", 4, 9, 0, 1)),
            ("strip", [("DrawEx", 6, 7, 20, 1)], ("DrawEx", 4, 15, 0, 1)),
            ("appended", [("DrawEx", 4, 6, 8, 1), ("DrawEx", 4, 6, 30, 1)], ("DrawEx", 4, 12, 0, 1)),
            ("instances", [("DrawEx", 4, 3, 5, 3)], ("DrawEx", 4, 9, 0, 1)),
            ("points", [("DrawEx", 1, 1, 7, 2), ("DrawEx", 1, 1, 0, 6)], ("DrawEx", 4, 6, 2, 1))):
        for discard in (0, 1):
            p = Scene(depth=0)
            p.vertex(*[shaders.store(0x20, 1 + i, base=4 * i) for i in range(4)], streams=1)
            p.write(shaders.RECORD, 0x2000, shaders.STREAM, 64, 0, 0, 0, 0, shaders.STREAM + 0x8000), p.fill(shaders.STREAM, 0, 0x2000)
            p.gx("SetStreamOutBuffer", 0, shaders.RECORD), p.gx("SetStreamOutContext", 0, 0, 1), p.gx("SetStreamOutEnable", 1)
            if name == "points":
                # Each instance has a vertex of its own.
                own = [shaders.semantic(3 + i, 16 * i) for i in range(4)]
                p.write(shaders.FETCH, shaders.pairs((2, 3 << 23 | 3 << 10), (0, 0x8A000000), *[row for (a, b), rest in own for row in ((a | 3 << 24 | 1 << 5, b), rest)]))
                p.gx("SetFetchShader", shaders.FS)
            # Either the pixels are cut off or there are none to begin with.
            p.gx("SetRasterizerClipControl", 0, 1) if discard else p.gx("SetScissor", 0, 0, 0, 0)
            for draw, *args in passes:
                p.gx(draw, *args)
            p.gx("SetStreamOutEnable", 0), p.vertex()
            p.gx("SetRasterizerClipControl", 1, 1), p.gx("SetScissor", 0, 0, p.width, p.height)
            # Streams are little-endian, so these attributes come without a swap.
            fetched = [(2, 3 << 23 | 3 << 10), (0, 0x8A000000)]
            for i in range(4):
                words, (at, last) = shaders.semantic(3 + i, 16 * i)
                fetched += [words, (at & ~(3 << 16), last)]
            p.write(shaders.FETCH, shaders.pairs(*fetched))
            p.gx("SetFetchShader", shaders.FS), p.gx("SetAttribBuffer", 0, 0x2000, 64, shaders.STREAM)
            p.shown(again), p.done(f"streamed-{name}" + "-discarded" * discard)
    # The program takes one of the values from a picture.
    for form in (0x1A, 0x31):
        p = Scene(depth=0)
        p.write(shaders.IMAGE, random.Random(form).randbytes(0x4000)), p.texture(shaders.SURFACE, 16, 16, form, 4, shaders.IMAGE, mips=1, mip_base=0, swizzle_map=0x00010203)
        p.gx("SetVertexTexture", shaders.SURFACE, 1), p.gx("InitSampler", shaders.SAMPLER, 2, 0), p.gx("SetVertexSampler", shaders.SAMPLER, 2)
        p.vertex((10, 1 << 23), *[shaders.store(0x20, 1 + i, base=4 * i) for i in range(4)], streams=1,
                 tail=[(0x13 | 1 << 8 | 2 << 16, 2 | shaders.SAME << 9 | 0xF << 28), (2 << 15 | shaders.SAME << 20, 0)])
        p.write(shaders.RECORD, 0x2000, shaders.STREAM, 64, 0, 0, 0, 0, shaders.STREAM + 0x8000), p.fill(shaders.STREAM, 0, 0x2000)
        p.gx("SetStreamOutBuffer", 0, shaders.RECORD), p.gx("SetStreamOutContext", 0, 0, 1), p.gx("SetStreamOutEnable", 1)
        p.gx("SetRasterizerClipControl", 0, 1), p.gx("DrawEx", 4, 9, 4, 1), p.gx("SetStreamOutEnable", 0), p.vertex(), p.gx("SetRasterizerClipControl", 1, 1)
        fetched = [(2, 3 << 23 | 3 << 10), (0, 0x8A000000)]
        for i in range(4):
            words, (at, last) = shaders.semantic(3 + i, 16 * i)
            fetched += [words, (at & ~(3 << 16), last)]
        p.write(shaders.FETCH, shaders.pairs(*fetched)), p.gx("SetFetchShader", shaders.FS), p.gx("SetAttribBuffer", 0, 0x2000, 64, shaders.STREAM)
        p.shown(("DrawEx", 4, 9, 0, 1)), p.done(f"streamed-picture-{form:x}")
    # The start of a buffer is written again and again, and each time all of it is read, also where only the program wrote.
    p = Scene(depth=0)
    fetched = [(2, 3 << 23 | 3 << 10), (0, 0x8A000000)]
    for i in range(4):
        words, (at, last) = shaders.semantic(3 + i, 16 * i)
        fetched += [words, (at & ~(3 << 16), last)]
    plain = [(2, 3 << 23 | 3 << 10), (0, 0x8A000000), *[row for i in range(4) for row in shaders.semantic(3 + i, 16 * i)]]
    p.fill(shaders.STREAM, 0, 0x2000)
    for turn, (first, count) in enumerate(((4, 9), (20, 6), (30, 12), (8, 3))):
        if turn != 2:
            corner = [(-0.9, -0.9), (0.9, -0.8), (0.1 * turn, 0.9)]
            rows = [v for i, (x, y) in enumerate(corner) for v in (x, y, 0.5, 1, turn / 4, i / 2, 1, 1, *[0.5] * 8)]
            p.write(shaders.STREAM + 64 * 15, b"".join(shaders.bits(v).to_bytes(4, "little") for v in rows))
        p.vertex(*[shaders.store(0x20, 1 + i, base=4 * i) for i in range(4)], streams=1)
        p.write(shaders.FETCH, shaders.pairs(*plain)), p.gx("SetFetchShader", shaders.FS), p.gx("SetAttribBuffer", 0, 64 * 64, 64, shaders.CORNERS)
        p.write(shaders.RECORD, 0x2000, shaders.STREAM, 64, 0, 0, 0, 0, shaders.STREAM + 0x8000)
        p.gx("SetStreamOutBuffer", 0, shaders.RECORD), p.gx("SetStreamOutContext", 0, 0, 1), p.gx("SetStreamOutEnable", 1)
        p.gx("SetRasterizerClipControl", 0, 1), p.gx("DrawEx", 4, count, first, 1), p.gx("SetStreamOutEnable", 0), p.vertex()
        p.gx("SetRasterizerClipControl", 1, 1), p.write(shaders.FETCH, shaders.pairs(*fetched)), p.gx("SetFetchShader", shaders.FS)
        p.gx("SetAttribBuffer", 0, 0x2000, 64, shaders.STREAM), p.shown(("DrawEx", 4, 18, 0, 1))
    p.done("streamed-again")
    p = Scene(depth=0)
    p.vertex(*[shaders.store(0x20, 1 + i, base=4 * i) for i in range(4)], streams=1), p.shown(("DrawEx", 4, 9, 4, 1)), p.done("streamed-off")
    p = Scene(depth=0)
    p.pixel(shaders.export(0, 0, 0, end=True), masks=0), p.shown(("DrawEx", 4, 9, 4, 1)), p.done("streamed-nowhere")


def beyond():
    """Vertices whose colours lie past the end of their buffer get zeros."""
    p = Scene()
    p.gx("SetAttribBuffer", 1, 64 * 8 + 24, 64, shaders.CORNERS)
    body = [(2, 3 << 23 | 3 << 10), (0, 0x8A000000)]
    for i in range(4):
        (a, b), rest = shaders.semantic(3 + i, 16 * i)
        body += [(a + 0x100 * (i == 1), b), rest]
    p.write(shaders.FETCH, shaders.pairs(*body)), p.gx("SetFetchShader", shaders.FS)
    p.shown(("DrawEx", 4, 15, 4, 1)), p.done("beyond")


def copied():
    """The CPU copies a drawn picture with a plain copy, and the copy is shown."""
    for name in ("memcpy", "memmove", "OSBlockMove"):
        for mode in (1, 4):
            p = Scene(mode=mode)
            p.gx("QueryBegin", 0, shaders.QUERY), p.gx("DrawEx", 4, 9, 0, 1), p.gx("QueryEnd", 0, shaders.QUERY), p.gx("DrawDone")
            image, copy = graphics.COLOUR, graphics.VIDEO + 0x300000
            p.call(name, copy, image, 0x10000, 0), p.gx("Invalidate", 0x42, copy, 0x10000), p.write(SHOWN + 36, copy)
            show(p), p.done(f"copied-{name}-{mode}")


def cleared():
    """Clear with a program: its colours without blending and the clear depth, whatever the tests are. It gives its corners in pixels."""
    for name, value, blends, writes in (("near", 0.25, 0, 1), ("far", 0.75, 1, 1), ("kept", 0.25, 0, 0)):
        p = Scene()
        p.gx("QueryBegin", 0, shaders.QUERY), p.gx("SetClearDepth", shaders.SURFACE, f=[1]), p.gx("SetDepthOnlyControl", 1, 1, 7)
        at, pick = shaders.CORNERS + 0x2000, random.Random(5)
        places = [(0, 0), (32, 0), (0, 24), (32, 24), *[(pick.uniform(-6, 38), pick.uniform(-4, 28)) for _ in range(12)]]
        p.write(at, *[shaders.bits(v) for x, y in places for v in (x, y, pick.random(), 1, *[pick.random() for _ in range(12)])])
        p.gx("SetAttribBuffer", 0, 64 * 16, 64, at)
        p.gx("SetSpecialState", 0, 1), p.gx("DrawEx", 17, 4, 0, 1)
        p.gx("SetClearDepth", shaders.SURFACE, f=[value]), p.gx("SetDepthBuffer", shaders.SURFACE)
        p.gx("SetDepthOnlyControl", 1, writes, 0), p.gx("SetColorControl", 0xCC, blends, 0, 1)
        p.gx("DrawEx", 4, 9, 4, 1), p.gx("SetSpecialState", 0, 0)
        p.gx("SetAttribBuffer", 0, 64 * 64, 64, shaders.CORNERS)
        # Later draws see that depth.
        p.gx("SetDepthOnlyControl", 1, 1, 1), p.gx("SetColorControl", 0xCC, 0, 0, 1)
        p.gx("DrawEx", 4, 12, 13, 1), p.gx("QueryEnd", 0, shaders.QUERY), show(p), p.done(f"cleared-{name}")


def blended():
    """Mix colours in targets of 32-bit numbers."""
    for form in (0x80E, 0x81E, 0x823):
        for name, source, last, how in (("over", 4, 5, 0), ("add", 1, 1, 0), ("most", 1, 1, 3)):
            p = Scene(form=form, depth=0)
            p.gx("SetColorControl", 0xCC, 1, 0, 1), p.gx("SetBlendControl", 0, source, last, how, 0, source, last, how)
            p.pixel(shaders.export(0, 0, 0, end=True)), p.shown(("DrawEx", 4, 9, 4, 1), ("DrawEx", 4, 12, 13, 1)), p.done(f"blended-{form:x}-{name}")


def wide():
    """Lines with a width, alone and in chains, with flat colours, another facing and a program that turns polygons away."""
    for name, draw, width in (("list", (2, 8, 4, 1), 2), ("strip", (3, 6, 4, 1), 5), ("loop", (18, 5, 9, 1), 3), ("instances", (2, 6, 20, 2), 8)):
        for flat in (0, 1):
            p = Scene(64, 48)
            p.gx("SetLineWidth", f=[width]), p.gx("SetPolygonControl", 1, 1, 1, 0, 2, 2, 0, 0, 0)
            p.pixel(shaders.export(0, 0, 0, end=True), inputs=[0x400 * flat | 7, 8, 9])
            p.shown(("DrawEx", *draw)), p.done(f"wide-{name}" + "-flat" * flat)
    ends = ((-0.5, -0.6, 0.2, 1), (1.5, 1.2, -0.9, -0.5), (0.4, 0.9, -2, -1), (0.7, -0.8, 0.5, 1), (0.1, 0.1, -3, -1), (0.2, 0.2, -4, -2))
    for name, how in (("behind", 0), ("behind-flat", 0x400), ("behind-linear", 0x1000)):
        p = Scene(64, 48)
        p.write(shaders.CORNERS, *[shaders.bits(v) for i, end in enumerate(ends) for v in (*end, i / 6, 1 - i / 6, 0.5, 1, *[0.5] * 8)])
        p.pixel(shaders.export(0, 0, 0, end=True), inputs=[how | 7, 8, 9])
        p.gx("SetLineWidth", f=[5]), p.shown(("DrawEx", 2, 6, 0, 1)), p.done(f"wide-{name}")


def reaching():
    """Draw past the width of a target, as far as its rows go in memory, and see that in a wider target of the same memory."""
    for name, depth, scissor in (("plain", 0, 32), ("depth", 0x11, 32), ("cut", 0, 27)):
        p = Scene(20, 24, depth=depth)
        p.gx("SetViewport", f=[0, 0, 32, 24, 0, 1]), p.gx("SetScissor", 0, 0, scissor, 24)
        p.gx("QueryBegin", 0, shaders.QUERY), p.gx("DrawEx", 5, 4, 0, 1), p.gx("DrawEx", 4, 9, 4, 1), p.gx("QueryEnd", 0, shaders.QUERY)
        other = SHOWN + 0x400
        p.surface(other, 32, 24, 0x1A, 4, graphics.COLOUR, usage=2), p.gx("InitColorBufferRegs", other)
        p.gx("CopyColorBufferToScanBuffer", other, 1), p.gx("SwapScanBuffers"), p.gx("DrawDone"), p.gx("WaitForVsync")
        p.frames.append(0x1A), p.done(f"reaching-{name}")


def uneven():
    """Draw into two targets of different sizes, then see each of them."""
    for name, width, height, depth in (("narrow", 20, 24, 0), ("low", 32, 9, 0), ("both", 11, 13, 0), ("crossed", 40, 13, 0), ("depth", 20, 24, 0x11)):
        p = Scene(32, 24, depth=depth)
        p.width, p.height = width, height
        p.target(1, 0x1A), p.pixel(shaders.export(0, 0, 0), shaders.export(0, 1, 1, end=True), targets=2)
        p.gx("SetTargetChannelMasks", 15, 15, *[0] * 6), p.gx("SetScissor", 0, 0, 40, 24), p.gx("SetViewport", f=[0, 0, 40, 24, 0, 1])
        p.shown(("DrawEx", 5, 4, 0, 1), ("DrawEx", 4, 9, 4, 1)), p.done(f"uneven-{name}")


def reused():
    """Draw, let the program write into the same memory without a word to the GPU, then see all of it in another layout."""
    for name, at, size in (("nothing", 0, 0), ("piece", 0x100, 0x100), ("words", 0x240, 8), ("end", 0x700, 0x100)):
        p = Scene(depth=0)
        p.gx("QueryBegin", 0, shaders.QUERY), p.gx("DrawEx", 4, 9, 4, 1), p.gx("QueryEnd", 0, shaders.QUERY), p.gx("DrawDone")
        if size:
            p.fill(graphics.COLOUR + at, 0xE7, size)
        other = SHOWN + 0x400
        p.surface(other, p.width, p.height, 0x1A, 1, graphics.COLOUR, usage=2), p.gx("InitColorBufferRegs", other)
        p.gx("CopyColorBufferToScanBuffer", other, 1), p.gx("SwapScanBuffers"), p.gx("DrawDone"), p.gx("WaitForVsync")
        p.frames.append(0x1A), p.done(f"reused-{name}")
    # Much later the memory has another use, and most of what the program writes there may be as before. One ends within a page.
    for name, height, size, mark in (("late", 24, 0x1000, True), ("end-late", 48, 0x1800, False)):
        p = Scene(height=height, depth=0)
        p.gx("QueryBegin", 0, shaders.QUERY), p.gx("DrawEx", 4, 9, 4, 1), p.gx("QueryEnd", 0, shaders.QUERY), p.gx("DrawDone")
        for _ in range(4):
            p.gx("SwapScanBuffers"), p.gx("DrawDone"), p.gx("WaitForVsync"), p.frames.append(0x1A)
        p.fill(graphics.COLOUR, 0, size)
        if mark:
            p.fill(graphics.COLOUR + 0x240, 0xE7, 8)
        other = SHOWN + 0x400
        p.surface(other, p.width, p.height, 0x1A, 1, graphics.COLOUR, usage=2), p.gx("InitColorBufferRegs", other)
        p.gx("CopyColorBufferToScanBuffer", other, 1), p.gx("SwapScanBuffers"), p.gx("DrawDone"), p.gx("WaitForVsync")
        p.frames.append(0x1A), p.done(f"reused-{name}")
    # Formats that the GPU keeps in other ones.
    for form in (0x02, 0x08, 0x0A, 0x0B, 0x0C, 0x19):
        p = Scene(form=form, depth=0)
        p.gx("QueryBegin", 0, shaders.QUERY), p.gx("DrawEx", 4, 9, 4, 1), p.gx("QueryEnd", 0, shaders.QUERY), p.gx("DrawDone")
        other = SHOWN + 0x400
        p.surface(other, p.width, p.height, form, 1, graphics.COLOUR, usage=2), p.gx("InitColorBufferRegs", other), p.gx("SetColorBuffer", other, 0)
        p.gx("SetScissor", 8, 0, 4, 12), p.gx("DrawEx", 4, 6, 20, 1)
        p.gx("CopyColorBufferToScanBuffer", SHOWN, 1), p.gx("SwapScanBuffers"), p.gx("DrawDone"), p.gx("WaitForVsync")
        p.frames.append(form), p.done(f"reused-{form:02x}")


def read():
    """Draw a small picture and read it frames later without a word to the GPU, twice, the second time over the first."""
    for form in (0x1A, 0x08, 0x806, 0x80E):
        p = Scene(form=form, depth=0)
        other, copy = SHOWN + 0x400, graphics.VIDEO + 0x800000
        for turn in range(2):
            p.gx("QueryBegin", 0, shaders.QUERY), p.gx("DrawEx", 4, 9, 4 + 9 * turn, 1), p.gx("QueryEnd", 0, shaders.QUERY)
            for _ in range(4):
                p.gx("CopyColorBufferToScanBuffer", SHOWN, 1), p.gx("SwapScanBuffers"), p.gx("DrawDone"), p.gx("WaitForVsync"), p.frames.append(form)
            p.value(10, graphics.COLOUR - 4), p.value(11, copy - 4)
            p.code += [*program.load(12, 1024), 0x7D8903A6, 0x850A0004, 0x950B0004, 0x4200FFF8]
            p.surface(other, p.width, p.height, form, 4, copy, usage=2), p.gx("InitColorBufferRegs", other), p.gx("Invalidate", 0x42, copy, 4096)
            p.gx("CopyColorBufferToScanBuffer", other, 1), p.gx("SwapScanBuffers"), p.gx("DrawDone"), p.gx("WaitForVsync"), p.frames.append(form)
        p.done(f"read-{form:x}", limit=100_000_000)


def chains():
    """Draw the levels of a texture one by one, look at each through it, and again after a change by the GPU or the program."""
    width, height, levels = 128, 64, 3
    for name, form, other in (("same", 0x1A, 0x1A), ("numeric", 0x1A, 0x41A), ("small", 0x08, 0x08)):
        p = Scene(depth=0)
        def draw(level, first):
            p.surface(SHOWN + 0x400, width, height, form, 4, shaders.IMAGE, mips=levels, mip_base=shaders.IMAGE + 0xA000, usage=3, view=(level, 0, 1))
            p.gx("InitColorBufferRegs", SHOWN + 0x400), p.gx("SetColorBuffer", SHOWN + 0x400, 0)
            p.gx("SetViewport", f=[0, 0, width >> level, height >> level, 0, 1]), p.gx("SetScissor", 0, 0, width >> level, height >> level)
            p.pixel(shaders.export(0, 0, 0, end=True)), p.gx("QueryBegin", 0, shaders.QUERY)
            p.gx("DrawEx", 5, 4, 0, 1), p.gx("DrawEx", 4, 9, first, 1), p.gx("QueryEnd", 0, shaders.QUERY)
            p.gx("Invalidate", 0x42, 0, 0xFFFFFFFF)
        def look():
            p.gx("SetColorBuffer", SHOWN, 0)
            p.gx("SetViewport", f=[0, 0, p.width, p.height, 0, 1]), p.gx("SetScissor", 0, 0, p.width, p.height)
            p.pixel((2, 1 << 23), shaders.export(0, 0, 3, end=True), (0x10 | 1 << 8 | 1 << 16, 3 | shaders.SAME << 9 | 0xF << 28), (2 << 15 | shaders.SAME << 20, 0))
            for level in range(levels):
                p.gx("InitSampler", shaders.SAMPLER, 0, 0), p.gx("InitSamplerZMFilter", shaders.SAMPLER, 0, 1)
                p.gx("InitSamplerLOD", shaders.SAMPLER, f=[level, level, 0]), p.gx("SetPixelSampler", shaders.SAMPLER, 2)
                p.shown(("DrawEx", 5, 4, 0, 1))
        for level in range(levels):
            draw(level, 4 + 9 * level)
        p.texture(shaders.SURFACE, width, height, other, 4, shaders.IMAGE, mips=levels, mip_base=shaders.IMAGE + 0xA000)
        p.gx("SetPixelTexture", shaders.SURFACE, 1)
        look(), draw(1, 40), look()
        p.gx("DrawDone"), p.fill(shaders.IMAGE + 0x100, 0xE7, 0x200), p.gx("Invalidate", 0x42, shaders.IMAGE, 0x10000), look()
        # Pixels that go through memory lose what the format has no room for.
        p.frames = [form] * len(p.frames)
        p.done(f"chain-{name}", limit=100_000_000)


def sliced_chains():
    """Draw each slice of each level of a texture, then look at all levels from one slice on, again after a change, and as another number."""
    width, height, levels, slices = 64, 64, 2, 6
    image, small = graphics.VIDEO + 0x800000, graphics.VIDEO + 0x900000
    for name, dim, other in (("array", 5, 0x1A), ("numeric", 5, 0x41A), ("cube", 3, 0x1A)):
        p = Scene(depth=0)
        def surface(at, form, *view, usage=3):
            p.surface(at, width, height, form, 4, image, dim=dim, depth=slices, mips=levels, mip_base=small, usage=usage, view=view)
        def draw(level, slot, first):
            surface(SHOWN + 0x400, 0x1A, level, slot, 1)
            p.gx("InitColorBufferRegs", SHOWN + 0x400), p.gx("SetColorBuffer", SHOWN + 0x400, 0)
            p.gx("SetViewport", f=[0, 0, width >> level, height >> level, 0, 1]), p.gx("SetScissor", 0, 0, width >> level, height >> level)
            p.pixel(shaders.export(0, 0, 0, end=True)), p.gx("QueryBegin", 0, shaders.QUERY)
            p.gx("DrawEx", 5, 4, 0, 1), p.gx("DrawEx", 4, 9, first, 1), p.gx("QueryEnd", 0, shaders.QUERY), p.gx("Invalidate", 0x42, 0, 0xFFFFFFFF)
        def look(first):
            # The slices of a cube are looked at as those of an array.
            p.surface(shaders.SURFACE, width, height, other, 4, image, dim=5, depth=slices, mips=levels, mip_base=small, view=(0, levels, first, slices - first, 0x00010203))
            p.gx("InitTextureRegs", shaders.SURFACE), p.gx("SetPixelTexture", shaders.SURFACE, 1), p.gx("SetColorBuffer", SHOWN, 0)
            p.gx("SetViewport", f=[0, 0, p.width, p.height, 0, 1]), p.gx("SetScissor", 0, 0, p.width, p.height)
            p.pixel((2, 1 << 23), shaders.export(0, 0, 3, end=True), (0x10 | 1 << 8 | 1 << 16, 3 | shaders.SAME << 9 | 3 << 28), (2 << 15 | shaders.SAME << 20, 0))
            for level in range(levels):
                p.gx("InitSampler", shaders.SAMPLER, 0, 0), p.gx("InitSamplerZMFilter", shaders.SAMPLER, 0, 1)
                p.gx("InitSamplerLOD", shaders.SAMPLER, f=[level, level, 0]), p.gx("SetPixelSampler", shaders.SAMPLER, 2)
                p.shown(("DrawEx", 5, 4, 0, 1))
        for level in range(levels):
            for slot in range(slices):
                draw(level, slot, 4 + 5 * slot + level)
        for first in range(0, slices, 2):
            look(first)
        draw(1, 2, 40), look(2), look(0)
        p.frames = [0x1A] * len(p.frames)
        p.done(f"chain-sliced-{name}", limit=100_000_000)


def renumbered():
    """Draw over an image as another kind of number, and look at it as that."""
    for before, after in ((0x21A, 0x1A), (0x1A, 0x41A), (0x41A, 0x21A), (0x11A, 0x1A)):
        p = Scene()
        p.pixel(shaders.export(0, 0, 0), shaders.export(0, 1, 1, end=True), targets=2)
        for form in (before, after):
            p.target(1, form), p.shown(("DrawEx", 4, 3, 4 + form % 7, 1))
        p.done(f"renumbered-{before:x}-{after:x}")


def moved():
    """Draw, copy the colours or the depth into another image with one call, and look at that as a texture, again after more draws."""
    other, away, seen = SHOWN + 0x400, graphics.VIDEO + 0x800000, graphics.VIDEO + 0x900000

    def scene(name, form, call, source, slices=1, there=away, clears=1, **options):
        p = Scene(**options)
        depth = options.get("depth", 0x11)
        for turn in range(2):
            slot = slices - 1 - turn if slices > 1 else 0
            p.gx("SetColorBuffer", SHOWN, 0), p.pixel(shaders.export(0, 0, 0, end=True))
            if depth:
                if turn < clears:
                    p.gx("ClearDepthStencilEx", shaders.SURFACE, 0x42, 3, f=[1])
                p.gx("SetDepthOnlyControl", 1, 1, 1)
            p.gx("QueryBegin", 0, shaders.QUERY), p.gx("DrawEx", 4, 12, 4 + 13 * turn, 1), p.gx("QueryEnd", 0, shaders.QUERY)
            p.surface(other, p.width, p.height, form, 4, there, dim=5 if slices > 1 else 1, depth=slices)
            if call == "CopySurface":
                p.gx(call, source, 0, 0, other, 0, slot)
            else:
                p.gx(call, source, other, 0, slot)
            p.gx("Invalidate", 0x42, 0, 0xFFFFFFFF)
            p.surface(shaders.SURFACE + 0x400, p.width, p.height, form, 4, there, dim=5 if slices > 1 else 1, depth=slices, view=(0, 1, slot, 1, 0x00010203))
            p.gx("InitTextureRegs", shaders.SURFACE + 0x400), p.gx("SetPixelTexture", shaders.SURFACE + 0x400, 1)
            p.surface(other, p.width, p.height, 0x1A, 4, seen, usage=2), p.gx("InitColorBufferRegs", other), p.gx("SetColorBuffer", other, 0)
            p.gx("InitSampler", shaders.SAMPLER, 0, 0), p.gx("SetPixelSampler", shaders.SAMPLER, 2), p.gx("SetDepthOnlyControl", 0, 0, 7)
            p.pixel((2, 1 << 23), shaders.export(0, 0, 3, end=True), (0x10 | 1 << 8 | 1 << 16, 3 | shaders.SAME << 9 | (3 if slices > 1 else 0xF) << 28), (2 << 15 | shaders.SAME << 20, 0))
            p.gx("QueryBegin", 0, shaders.QUERY), p.gx("DrawEx", 5, 4, 0, 1), p.gx("QueryEnd", 0, shaders.QUERY)
            p.gx("CopyColorBufferToScanBuffer", other, 1), p.gx("SwapScanBuffers"), p.gx("DrawDone"), p.gx("WaitForVsync"), p.frames.append(form if form in (8,) else 0x1A)
        p.done(f"moved-{name}", limit=100_000_000)

    for name, form in (("same", 0x1A), ("numeric", 0x41A), ("small", 0x08), ("half", 0x820), ("real", 0x823)):
        scene(name, form, "CopySurface", SHOWN, depth=0)
    scene("slices", 0x1A, "CopySurface", SHOWN, 3, depth=0), scene("slices-half", 0x820, "CopySurface", SHOWN, 3, depth=0)
    for depth in (0x05, 0x11, 0x811, 0x80E):
        for form in (0x05, 0x11, 0x811, 0x80E):
            scene(f"depth-{depth:x}-{form:x}", form, "ConvertDepthBufferToTextureSurface", shaders.SURFACE, depth=depth)
        scene(f"depth-{depth:x}-plain", depth, "CopySurface", shaders.SURFACE, depth=depth)
        # Where it is, and then drawn to again as it came out or after a clear.
        for clears in (1, 2):
            scene(f"depth-{depth:x}-here-{clears}", depth, "ConvertDepthBufferToTextureSurface", shaders.SURFACE, there=shaders.DEPTH, clears=clears, depth=depth)
    scene("depth-slices", 0x80E, "ConvertDepthBufferToTextureSurface", shaders.SURFACE, 2)


def sliced():
    """Draw to each slice of an image, let the program copy its memory, and show the slices of the copy."""
    width, height, slices = 128, 64, 3
    image, copy = graphics.VIDEO + 0x800000, graphics.VIDEO + 0x900000

    def moved(p):
        p.gx("DrawDone"), p.call("memcpy", copy, image, 0x40000), p.gx("Invalidate", 0x42, copy, 0x40000)

    def colour(p, form, base, slot, mode=4):
        p.surface(SHOWN + 0x400, width, height, form, mode, base, dim=5, depth=slices, usage=3, view=(0, slot, 1))
        p.gx("InitColorBufferRegs", SHOWN + 0x400)

    def scan(p, form):
        p.gx("CopyColorBufferToScanBuffer", SHOWN + 0x400, 1), p.gx("SwapScanBuffers"), p.gx("DrawDone"), p.gx("WaitForVsync"), p.frames.append(form)

    for form, mode in ((0x1A, 4), (0x1A, 2), (0x1A, 1), (0x08, 4), (0x19, 4), (0x816, 4), (0x41A, 4)):
        p = Scene(width, height, depth=0)
        p.fill(image, 0, 0x40000), p.gx("QueryBegin", 0, shaders.QUERY)
        for slot in range(slices):
            colour(p, form, image, slot, mode), p.gx("SetColorBuffer", SHOWN + 0x400, 0), p.gx("DrawEx", 4, 9, 4 + 9 * slot, 1)
        p.gx("QueryEnd", 0, shaders.QUERY), moved(p)
        for slot in range(slices):
            colour(p, form, copy, slot, mode), scan(p, form)
        # A plain image in the same memory takes part of the first slice and gives it back changed.
        p.surface(SHOWN + 0x500, 64, 32, form, 1, image, usage=2), p.gx("InitColorBufferRegs", SHOWN + 0x500), p.gx("SetColorBuffer", SHOWN + 0x500, 0)
        p.gx("SetScissor", 8, 4, 40, 8), p.gx("QueryBegin", 0, shaders.QUERY), p.gx("DrawEx", 4, 9, 40, 1), p.gx("QueryEnd", 0, shaders.QUERY)
        for slot in range(slices):
            colour(p, form, image, slot, mode), scan(p, form)
        p.done(f"sliced-{form:02x}-{mode}", limit=100_000_000)
    for form in (0x05, 0x11, 0x80E):
        p = Scene(width, height, depth=0)
        def depth(base, slot):
            p.surface(shaders.SURFACE, width, height, form, 4, base, dim=5, depth=slices, usage=4, size=43, view=(0, slot, 1))
            p.gx("InitDepthBufferRegs", shaders.SURFACE), p.gx("SetDepthBuffer", shaders.SURFACE)
        p.fill(image, 0, 0x40000), p.gx("SetDepthOnlyControl", 1, 1, 7), p.gx("QueryBegin", 0, shaders.QUERY)
        for slot in range(slices):
            depth(image, slot), p.gx("DrawEx", 5, 4, 0, 1), p.gx("DrawEx", 4, 9, 4 + 9 * slot, 1)
        p.gx("QueryEnd", 0, shaders.QUERY), moved(p)
        # Later draws pass where they are nearer than the copied slice.
        p.gx("SetDepthOnlyControl", 1, 0, 1)
        for slot in range(slices):
            depth(copy, slot), p.shown(("DrawEx", 4, 12, 13 + slot, 1))
        p.done(f"sliced-depth-{form:02x}", limit=100_000_000)


def run(exe, path, renderer, folder, frames, limit):
    folder.mkdir(parents=True, exist_ok=True)
    report = folder / "report.json"
    for old in [report, *folder.glob("gx2-*.png")]:
        old.unlink(missing_ok=True)
    command = [exe, "run", path, "--application", "--renderer", renderer, "--max-cycles", str(limit), "--report", report,
               "--png", folder, ",".join(map(str, range(frames)))]
    result = subprocess.run(command, capture_output=True, text=True, timeout=60)
    assert report.exists(), result.stderr[-400:]
    return json.loads(report.read_text())


def differences(a, b, width, height, tolerance):
    """The texels that differ by more than the tolerance in a channel, and the largest difference."""
    out, most = 0, 0
    for y in range(height):
        for x in range(width):
            at = 3 * ((2 * y + 1) * HEIGHT // (2 * height) * WIDTH + (2 * x + 1) * WIDTH // (2 * width))
            d = max(abs(i - j) for i, j in zip(a[at:at + 3], b[at:at + 3]))
            out, most = out + (d > tolerance), max(most, d)
    return out, most


def one(exe, drawer, case, tolerance, keep):
    label, p, limit = case
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as folder:
        folder = Path(folder) if not keep else keep / label
        folder.mkdir(parents=True, exist_ok=True)
        path = folder / "Test.rpx"
        path.write_bytes(p.image())
        try:
            reports = [run(exe, path, name, folder / name, len(p.frames), limit) for name in ("software", drawer)]
        except (AssertionError, subprocess.TimeoutExpired) as error:
            return label, [], Counter(), str(error)[:300]
        found = []
        for i, form in enumerate(p.frames):
            files = [folder / name / f"gx2-tv-{i}.png" for name in ("software", drawer)]
            if not files[0].exists() and not files[1].exists():
                continue
            if not all(f.exists() for f in files):
                return label, found, Counter(), f"frame {i} is missing"
            a, b = (graphics.pixels(f)[1] for f in files)
            # The GPU keeps eight bits where the guest has four to six.
            coarse = {0x08: 9, 0x0A: 9, 0x0B: 18}.get(form & 63, 0)
            found.append((i, form, *differences(a, b, p.width, p.height, max(tolerance, coarse)), p.width * p.height))
        if not found:
            return label, found, Counter(), "nothing was shown"
        renderer = reports[1]["gx2"]["renderer"]
        why = Counter({k: v for k, v in renderer["fallbacks"].items()})
        why["drawn on the GPU"] = renderer["draws"]
        # The counted samples have a "frame" of their own. The GPU counts within queries alone.
        counts = [r["gx2"]["passed_samples"] for r in reports]
        apart = 100 * abs(counts[0] - counts[1]) // max(1, *counts)
        if label != "gates":
            found.append(("samples", 0, abs(counts[0] - counts[1]), apart, max(counts)))
        if getattr(p, "whole", False) and renderer["fallbacks"]:
            return label, found, why, "not all of it is drawn on the GPU"
        stops = [r["stop"] for r in reports]
        return label, found, why, "" if stops[0] == stops[1] else f"stops {stops}"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--renderer", choices=("metal", "vulkan"), default="metal" if sys.platform == "darwin" else "vulkan")
    parser.add_argument("--exe", type=Path, help="target/wii-u-metal or target/wii-u-vulkan")
    parser.add_argument("--only", default="")
    parser.add_argument("--count", type=int, default=30, help="random programs of each kind")
    parser.add_argument("--tolerance", type=int, default=6, help="of 255, in a channel")
    parser.add_argument("--share", type=float, default=0.03, help="of the texels that may differ more, such as edges")
    parser.add_argument("--keep", type=Path, help="keep programs, reports and frames here")
    parser.add_argument("--jobs", type=int, default=4)
    args = parser.parse_args()
    exe = (args.exe or ROOT / f"target/wii-u-{args.renderer}").resolve()
    for group in (shaders.indices, shaders.packets, shaders.conditions, shaders.gates, shaders.uniforms, shaders.packed, shaders.geometry, streamed, beyond, copied, cleared, blended, wide, reaching, uneven, reused, read, chains, sliced_chains, renumbered, moved, sliced):
        group()
    plain = Scene.__init__, Scene.gx, Scene.pixel, Scene.write
    tame(), shaders.states(args.count)
    Scene.__init__, Scene.gx, Scene.pixel, Scene.write = plain
    shaders.textures(args.count)
    for group in arithmetic.SCENES:
        group()
    arithmetic.programs(args.count)
    chosen = [(label, p, PERIOD * 200) for label, p, _, _, stop in cases if stop == "returned" and args.only in label and getattr(p, "frames", None)]
    total, bad, frames = Counter(), 0, 0
    (ROOT / "target").mkdir(exist_ok=True)
    with ThreadPoolExecutor(args.jobs) as pool:
        for (label, p, _), (_, found, why, error) in zip(chosen, pool.map(lambda c: one(exe, args.renderer, c, args.tolerance, args.keep and args.keep.resolve()), chosen)):
            wrong = [f"{i} ({form:x}): {n} of {size}, most {most}" for i, form, n, most, size in found if n > (0 if getattr(p, "exact", False) else max(2, args.share * size))]
            total.update(why)
            frames += max(0, len(found) - 1)
            bad += bool(wrong or error)
            if wrong or error:
                print(f"DIFFERENT {label}: {error} {'; '.join(wrong)}", {k: v for k, v in why.items()})
    print(f"{len(chosen) - bad} of {len(chosen)} programs look the same, {frames} frames")
    for reason, count in total.most_common():
        print(f"{count:6} {reason}")
    sys.exit(1 if bad else 0)
