"""Draw with synthetic guest programs and compare both Wii U runners."""
import argparse
from pathlib import Path
import random
import sys

import graphics
from graphics import AUX, COLOUR, DEPTH, END, LIST, OUT, RECORD, STACK_END, VIDEO, Guest, bits, cases, little
from program import DATA, compare

FETCH, VERTEX, PIXEL, EXPORT, GEOMETRY, COPY = (VIDEO + 0x300000 + 0x400 * i for i in range(6))
CORNERS, INDICES, STREAM, IMAGE, RINGS, UNIFORM = (VIDEO + 0x310000 + 0x10000 * i for i in range(6))
FS, VS, PS, GS, TARGET, SURFACE, SAMPLER, QUERY = (DATA + 0x1000 + 0x200 * i for i in range(8))
SAME = 0x688  # xyzw
CALL = (0, 0x13 << 23)
FORMATS = [0x01, 0x07, 0x08, 0x0A, 0x0B, 0x0F, 0x19, 0x1A, 0x1A, 0x1A, 0x1A, 0x1B, 0x1F, 0x11A, 0x21A, 0x31A, 0x41A, 0x10D, 0x11D, 0x322,
           0x806, 0x80E, 0x810, 0x816, 0x81E, 0x820, 0x823]


def export(kind, index, register, selectors=SAME, end=False):
    return index | kind << 13 | register << 15, 0x27 << 23 | end << 21 | selectors


def store(opcode, register, mask=15, end=False, base=0):
    return register << 15 | base, opcode << 23 | end << 21 | mask << 12


def position(register):
    return export(1, 60, register, end=True)


def pairs(*rows):
    return little(*[word for row in rows for word in row])


def fetch(buffer, target, offset=0, channel=0, source=0, clear=0, format=0x23):
    return (0x3C000000 | buffer << 8 | source << 16 | channel << 24 | clear << 5, format << 22 | SAME << 9 | target), (1 << 19 | offset, 0)


def semantic(name, offset, format=0x23):
    """An attribute from the first buffer, placed by the vertex program's semantic table."""
    return (0x3C00A001, format << 22 | SAME << 9 | name), (1 << 19 | 2 << 16 | offset, 0)


class Scene(Guest):
    """A session with a target, programs and 64 vertices of a position, a colour and two more vectors."""

    def __init__(self, width=32, height=24, form=0x1A, mode=4, aa=0, depth=0x11, seed=1, rough=False):
        super().__init__(context=True)
        self.width, self.height = width, height
        self.rng = random.Random(seed)
        self.spans = []
        self.target(0, form, mode, aa)
        if depth:
            self.surface(SURFACE, width, height, depth, 4, DEPTH, aa=aa, usage=4, size=43)
            self.gx("InitDepthBufferRegs", SURFACE), self.gx("SetDepthBuffer", SURFACE)
            self.fill(DEPTH, 0x55, 0x8000)
            self.spans.append((DEPTH, 0x8000))
        self.gx("SetAAMode", aa)
        self.gx("SetViewport", f=[0, 0, width, height, 0, 1]), self.gx("SetScissor", 0, 0, width, height)
        self.gx("SetDepthOnlyControl", 0, 0, 7), self.gx("SetPrimitiveRestartIndex", 0xFFFFFFFF)
        self.vertices(rough), self.programs()

    def target(self, slot, form, mode=4, aa=0):
        at = COLOUR + 0x20000 * slot
        self.surface(TARGET, self.width, self.height, form, mode, at, aa=aa, usage=2)
        if aa:
            self.write(TARGET + 128, AUX + 0x10000 * slot, 0x10000)
            self.fill(AUX + 0x10000 * slot, 0, 0x2000)
            self.spans.append((AUX + 0x10000 * slot, 0x2000))
        self.gx("InitColorBufferRegs", TARGET), self.gx("SetColorBuffer", TARGET, slot)
        self.fill(at, 0x33 * slot, 0x10000)
        self.spans.append((at, 0x10000))

    def vertices(self, rough):
        rng, rows = self.rng, []
        for i in range(64):
            w = rng.uniform(0.3, 3) if rough and rng.random() < 0.5 else 1
            if rough and rng.random() < 0.05:
                w = -w
            place = [rng.uniform(-1.3, 1.3) for _ in range(2)] if i >= 4 else [(-1, 1, -1, 1)[i], (1, 1, -1, -1)[i]]
            rows += [place[0] * w, place[1] * w, rng.uniform(0, 1) * w, w, *[rng.uniform(-0.1, 1.1) for _ in range(3)], rng.random(),
                     rng.uniform(0, 1), rng.uniform(0, 1), 0, 1, *[rng.uniform(-1, 3) for _ in range(4)]]
        self.write(CORNERS, *[bits(v) for v in rows])
        self.gx("SetAttribBuffer", 0, 64 * 64, 64, CORNERS)

    def vertex(self, *extra, streams=0, control=0, tail=(), whole=(), at=VERTEX, registers=8):
        body = [*whole] or [CALL, *extra, *[export(2, i, i + 2) for i in range(3)], position(1), *tail]
        self.write(at, pairs(*body))
        record = [0] * 77
        record[0], record[2], record[3:5] = registers, 2 << 1, [1, 0xFF090807]
        record[14], record[15:21] = control, [0xFFFFFFFF, 4, 3, 4, 5, 6]
        record[49], record[52:55], record[68:73] = streams, [8 * len(body), at, 0], [1, 16, 16, 16, 16]
        self.write(VS, *record), self.gx("SetVertexShader", VS)

    def pixel(self, *body, inputs=(7, 8, 9), place=0, facing=0, targets=1, control=0, enabled=None, masks=0xFFFFFFFF, read_depth=0, registers=8):
        self.write(PIXEL, pairs(*body))
        record = [0] * 58
        record[0], record[1], record[2:5] = registers, 2 * targets, [len(inputs) | place, facing, len(inputs)]
        record[5:5 + len(inputs)] = inputs
        record[37:41] = masks, (1 << targets) - 1 if enabled is None else enabled, control, read_depth
        record[41:43] = 8 * len(body), PIXEL
        self.write(PS, *record), self.gx("SetPixelShader", PS)

    def programs(self):
        body = [(2, 3 << 23 | 3 << 10), (0, 0x8A000000)]
        for i in range(4):
            body += semantic(3 + i, 16 * i)
        self.write(FETCH, pairs(*body))
        self.write(FS, 0, 0, 8 * len(body), FETCH, 4, 0, 0, 0), self.gx("SetFetchShader", FS)
        self.vertex(), self.pixel(export(0, 0, 0, end=True))

    def begin(self, kind=0):
        self.gx("QueryBegin", kind, QUERY)

    def end(self, kind=0):
        self.gx("QueryEnd", kind, QUERY)
        if kind == 0:
            self.gx("QueryGetOcclusionResult", QUERY, OUT), self.sum(OUT, 8)
        self.sum(QUERY, 64)

    def look(self):
        for at, size in self.spans:
            self.sum(at, size)

    def shown(self, *draws):
        """Count and digest these draws."""
        self.begin()
        for name, *args in draws:
            self.gx(name, *args)
        self.end(), self.look()


def indices():
    p = Scene()
    p.shown(("DrawEx", 5, 4, 0, 1), ("DrawEx", 4, 12, 4, 1))
    values = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]
    for kind in (0, 1, 4, 9):
        size = 2 if kind in (0, 4) else 4
        data = b"".join(v.to_bytes(size, "little" if kind < 4 else "big") for v in values)
        p.write(INDICES, data), p.write(RECORD, 1 << 5, size, 10, INDICES)
        p.gx("ClearColor", TARGET, f=[0.25, 0.5, 0, 1])
        p.shown(("DrawIndexedEx", 6, 6, kind, INDICES, 2, 1), ("DrawIndexedEx2", 4, 6, kind, INDICES + 3 * size, 0xFFFFFFFF, 2, 7),
                ("RDrawIndexed", 4, RECORD, kind, 6, 3, 0xFFFFFFFF, 1))
        p.write(STACK_END - 3 * size, data[:3 * size])
        p.shown(("DrawIndexedEx", 4, 3, kind, STACK_END - 3 * size, 8, 1))
        p.memory_fault(f"index-end-{kind}", "DrawIndexedEx", 4, 4, kind, END - 3 * size, 2, 1)
        p.gx("DrawIndexedEx2", 4, 0xFFFFFFFF, kind, END, 0, 0, 1)
        p.fault(f"buffer-count-{kind}", "RDrawIndexed", 4, RECORD, kind, 8, 3, 0, 1)
        p.fault(f"index-below-{kind}", "DrawIndexedEx", 4, 3, kind, INDICES, 0xFFFFFFFF, 1)
    p.memory_fault("index-odd", "DrawIndexedEx", 4, 3, 9, INDICES + 2, 0, 1)
    p.fault("index-kind", "DrawIndexedEx", 4, 3, 2, INDICES, 0, 1), p.fault("topology", "DrawEx", 7, 3, 0, 1)
    p.fault("patch-mismatch", "DrawEx", 0x84, 3, 0, 1, kind=None), p.fault("instance-limit", "DrawIndexedEx2", 4, 3, 9, INDICES, 0, 2, 0xFFFFFFFF)
    p.done("indices")
    p = Scene(seed=2)
    p.write(INDICES, *[0, 1, 2, 3, 0xFFFF, 4, 5, 6, 7, 8, 0xFFFF, 0xFFFF, 9, 10, 11, 12, 13, 14, 15]), p.gx("SetPrimitiveRestartIndex", 0xFFFF)
    p.gx("SetPointSize", f=[3, 2.5]), p.gx("SetLineWidth", f=[1.5])
    for kind in (1, 2, 3, 4, 5, 6, 10, 11, 12, 13, 17, 18, 19, 20):
        p.shown(("DrawIndexedEx", kind, 19, 9, INDICES, 0, 1), ("DrawEx", kind, 13, 20, 2))
    p.done("topologies", limit=100_000_000)


def packets():
    p = Scene()
    p.write(INDICES, 0, 1, 2, 3, 4, 5), p.write(RECORD, 1 << 5, 4, 6, INDICES)
    p.gx("BeginDisplayListEx", LIST, 512, 0), p.gx("RDrawIndexed", 4, RECORD, 9, 3, 1, 0, 1)
    p.gx("DrawEx", 5, 4, 8, 2), p.gx("DrawIndexedEx2", 6, 4, 9, INDICES, 4, 1, 3)
    length = p.gx("EndDisplayList", LIST)
    p.sum(LIST, 512), p.gx("BeginDisplayListEx", LIST + 0x1000, 256, 0), p.gx("CallDisplayList", LIST, length)
    outer = p.gx("EndDisplayList", LIST + 0x1000)
    p.look(), p.write(RECORD, 0, 0, 0, 0), p.shown(("CallDisplayList", LIST + 0x1000, outer))
    p.pixel(export(0, 0, 0, 4 | 4 << 3 | 5 << 6 | 5 << 9, True)), p.write(INDICES + 4, 5, 6, 7)
    p.shown(("CallDisplayList", LIST + 0x1000, outer))
    p.write(LIST + 48, END), p.memory_fault("list-indices", "CallDisplayList", LIST, length)
    p.write(INDICES, bytes([2, 0, 3, 0, 4, 0]))
    start = [0x8958 // 4, 4, 0x10000 | 0x3CFF0 // 4, 0, 0, 0xC0002A00, 0, 0xC0002F00, 1]
    event = [0xC0024600, 0x15, OUT, 0]
    for packet in ([0xC0042700, 3, INDICES, 0, 3, 0], [0xC0032900, 3, 1, 0x00020003, 0x0004ABCD], [0xC0032E00, 3, 1, 0x02000300, 0x0400ABCD],
                   [0xC0012D00, 6, 2], [0xC0032B01, INDICES, 0, 2, 0]):
        data = [*start, *packet, *event]
        p.write(LIST, *data), p.shown(("CallDisplayList", LIST, 4 * len(data))), p.sum(OUT, 8)
    for i, packet in enumerate(([0xC0042700, 2, INDICES, 0, 3, 0], [0xC0032900, 5, 1, 0, 0], [0xC0012D00, 3, 0], [0xC0032B00, INDICES, 1, 2, 0])):
        q = p.fork()
        q.write(LIST, *start, *packet), q.fault(f"packet-{i}", "CallDisplayList", LIST, 4 * len(start + packet), kind=None)
    p.done("packets")


def conditions():
    p = Scene()
    other = QUERY + 64
    p.gx("QueryBegin", 0, other), p.gx("DrawEx", 4, 3, 0, 0), p.gx("QueryEnd", 0, other)
    for visible in (0, 1):
        for wait in (0, 1):
            for want in (0, 1):
                p.gx("QueryBeginConditionalRender", 0, other, wait, want)
                p.shown(("DrawEx", 4, 3, 8 * visible, 1), ("DrawIndexedEx", 4, 3, 9, END, 0, 0))
                p.gx("QueryEndConditionalRender")
        p.gx("QueryBegin", 0, other), p.gx("DrawEx", 5, 4, 0, 1), p.gx("QueryEnd", 0, other)
    p.done("conditions")


def gates():
    p = Scene()
    seen, unseen = QUERY + 64, QUERY + 128
    p.write(INDICES, bytes([2, 0, 3, 0, 4, 0, 0, 0]))
    for turn in range(2):
        # Nothing waits for the results between the queries and the draws that go by them.
        for at, draws in ((seen, 1), (unseen, 0)):
            p.gx("QueryBegin", 0, at), p.gx("DrawEx", 5, 4, 0, draws), p.gx("DrawEx", 5, 4, 0, draws * turn), p.gx("QueryEnd", 0, at)
        for i, (at, wait, want) in enumerate(((unseen, 0, 1), (seen, 0, 1), (seen, 0, 0), (unseen, 0, 0), (seen, 1, 0), (unseen, 1, 0))):
            p.gx("QueryBeginConditionalRender", 0, at, wait, want)
            p.gx("DrawEx", 4, 3, i, 1), p.gx("DrawEx", 17, 3, 3 + i, 1), p.gx("DrawIndexedEx", 4, 3, 0, INDICES, i, 1)
            for _ in range(40 * (i == 1)):
                p.gx("DrawEx", 4, 3, 8, 1)
            p.gx("QueryEndConditionalRender")
        p.shown(("DrawEx", 4, 3, 2, 1))
    p.done("gates")


def streams():
    p = Scene(depth=0)
    p.vertex(*[store(0x20 + i, 1 + i) for i in range(4)], streams=15)
    for i in range(4):
        at = STREAM + 0x400 * i
        p.write(RECORD, 16 * (5 + 3 * i), at, 16, 0, 0, 0, 0, STREAM + 0x2000 + 4 * i)
        p.fill(at, 0x55, 0x400), p.gx("SetStreamOutBuffer", i, RECORD), p.gx("SetStreamOutContext", i, 0, 1)
        p.spans.append((at, 0x400))
    p.gx("SetStreamOutEnable", 1)
    for draws in ([("DrawEx", 4, 3, 0, 1)], [("DrawEx", 6, 5, 3, 1)], [("DrawEx", 2, 9, 1, 1), ("DrawEx", 1, 9, 1, 1)]):
        p.gx("QueryBegin", 1, QUERY + 64), p.shown(*draws), p.gx("QueryEnd", 1, QUERY + 64), p.sum(QUERY + 64, 64)
        p.state()
    p.done("streams")


def states(count):
    """Random targets, tests, blending, polygon modes and pixel inputs."""
    for seed in range(count):
        rng = random.Random(1000 + seed)
        flag = lambda share=0.5: int(rng.random() < share)
        aa = rng.choice([0, 0, 0, 1, 2, 3])
        p = Scene(rng.randrange(8, 40), rng.randrange(8, 32), rng.choice(FORMATS), rng.choice([2, 4]), aa,
                  rng.choice([0, 0x05, 0x11, 0x80E, 0x81C]), seed, True)
        p.gx("SetPointSize", f=[rng.uniform(1, 9), rng.uniform(1, 9)]), p.gx("SetLineWidth", f=[rng.uniform(0.5, 4)])
        for step in range(5):
            targets = rng.choice([1, 1, 2])
            if targets == 2 and len(p.spans) < 6:
                p.target(1, rng.choice(FORMATS), 4, aa)
            exact = [export(0, i, rng.randrange(3), end=i == targets - 1) for i in range(targets)]
            extra = [flag(0.15) << 10 | flag(0.3) << 11 | flag(0.2) << 12 | flag(0.1) << 18 | rng.randrange(4) << 8 for _ in range(3)]
            p.pixel(*exact, inputs=[v | rng.choice([7, 8, 9]) for v in extra], targets=targets, read_depth=flag(),
                    place=flag(0.2) << 8 | 3 << 10, facing=flag(0.2) * (1 << 8 | rng.randrange(4) << 9 | 4 << 12))
            p.gx("SetDepthStencilControl", flag(0.8), flag(0.8), rng.choice([1, 3, 4, 6, 7]), flag(0.3), flag(), *[rng.randrange(8) for _ in range(8)])
            p.gx("SetStencilMask", *[rng.randrange(256) for _ in range(6)])
            p.gx("SetPolygonControl", flag(), flag(0.2), flag(0.2), flag(0.2), rng.randrange(3), rng.randrange(3), flag(), flag(), flag())
            p.gx("SetPolygonOffset", f=[rng.uniform(-40, 40) for _ in range(4)] + [rng.choice([0, 0.01])])
            p.gx("SetColorControl", 0xCC if flag(0.8) else rng.randrange(16) * 17, 3 * flag(), 0, 1)
            for slot in range(2):
                p.gx("SetBlendControl", slot, *[rng.randrange(11), rng.randrange(11), rng.randrange(5), flag(), rng.randrange(11), rng.randrange(11), rng.randrange(5)])
            p.gx("SetBlendConstantColor", f=[rng.random() for _ in range(4)])
            p.gx("SetTargetChannelMasks", *[15 if flag(0.8) else rng.randrange(16) for _ in range(targets)], *[0] * (8 - targets))
            p.gx("SetAlphaTest", flag(0.2), rng.randrange(8), f=[rng.random()]), p.gx("SetAlphaToMask", flag(0.15), rng.randrange(5))
            if flag(0.3):
                p.gx("SetViewport", f=[rng.uniform(-9, 9), rng.uniform(-9, 9), rng.uniform(5, 60), rng.uniform(-9, 60), 0, 1])
            p.shown(*[("DrawEx", rng.choice([1, 2, 3, 4, 4, 5, 6, 17, 18, 19, 20]), rng.randrange(3, 13), rng.randrange(40), rng.choice([1, 1, 2])) for _ in range(2)])
        p.done(f"state-{seed}", limit=100_000_000)


def textures(count):
    for seed in range(count):
        rng = random.Random(2000 + seed)
        p = Scene(seed=seed, rough=seed % 2 == 1)
        p.write(IMAGE, rng.randbytes(0x4000))
        for step in range(4):
            width, height, mips = rng.choice([(16, 16, 5), (32, 8, 4), (13, 7, 1), (64, 32, 3)])
            form = rng.choice([0x01, 0x07, 0x08, 0x0B, 0x19, 0x1A, 0x1A, 0x41A, 0x31, 0x32, 0x33, 0x34, 0x35, 0x80E, 0x820, 0x823])
            p.texture(SURFACE, width, height, form, rng.choice([2, 4]), IMAGE, mips=mips, mip_base=IMAGE + 0xA000 if mips > 1 else 0, swizzle_map={1: 0x00040405, 0x34: 0, 0x35: 0x00010001}.get(form, 0x00010203))
            p.gx("SetPixelTexture", SURFACE, 1)
            p.gx("InitSampler", SAMPLER, rng.randrange(7), rng.randrange(2)), p.gx("InitSamplerZMFilter", SAMPLER, 0, rng.randrange(3))
            p.gx("InitSamplerXYFilter", SAMPLER, rng.randrange(2), rng.randrange(2), rng.choice([0, 0, 2]))
            p.gx("InitSamplerLOD", SAMPLER, f=[0, 4, rng.uniform(-1, 1)]), p.gx("SetPixelSampler", SAMPLER, 2)
            opcode = rng.choice([0x10, 0x10, 0x11, 0x13, 0x14])
            p.pixel((2, 1 << 23), export(0, 0, 3, end=True), (opcode | 1 << 8 | rng.choice([1, 2]) << 16, 3 | SAME << 9 | 0xF << 28), (2 << 15 | SAME << 20, 0))
            p.shown(("DrawEx", 5, 4, 0, 1), ("DrawEx", 4, 9, rng.randrange(40), 1))
        p.done(f"texture-{seed}", limit=100_000_000)


def uniforms():
    p = Scene()
    move = lambda first, bank=0: [(first + bank | lane << 10 | (lane == 3) << 31, 0x19 << 7 | lane << 29 | 16 | 3 << 21) for lane in range(4)]
    p.pixel((2, 8 << 26 | 3 << 18), export(0, 0, 3, end=True), *move(256))
    p.gx("SetShaderModeEx", 1, 48, 64, 0, 0, 200, 192)
    for colour in ((1, 0, 0, 1), (0.25, 0.5, 2, 0.5)):
        p.write(RECORD, *[bits(v) for v in colour]), p.gx("SetPixelUniformReg", 0, 4, RECORD), p.shown(("DrawEx", 4, 3, 0, 1))
    p.gx("SetShaderModeEx", 0, 48, 64, 0, 0, 200, 192)
    p.write(UNIFORM, little(*[bits(v / 16) for v in range(64)])), p.gx("SetPixelUniformBlock", 0, 256, UNIFORM)
    p.pixel((2 | 1 << 30, 8 << 26 | 3 << 18), export(0, 0, 3, end=True), *move(130))
    p.shown(("DrawEx", 5, 4, 0, 1)), p.write(UNIFORM + 32, little(*[bits(v) for v in (0, 1, 0, 1)])), p.shown(("DrawEx", 4, 3, 0, 1))
    p.done("uniforms")


def packed():
    """Places of three words in a buffer that ends with the last one."""
    p = Scene()
    p.write(CORNERS + 0x2000, *[bits(v) for v in (-0.8, 0.8, 0.2, 0.8, 0.8, 0.4, -0.8, -0.8, 0.6, 0.8, -0.8, 0.8)])
    p.gx("SetAttribBuffer", 1, 48, 12, CORNERS + 0x2000)
    (a, b), rest = semantic(3, 0)
    body = [(2, 3 << 23 | 3 << 10), (0, 0x8A000000), (a + 0x100, b), rest]
    for i in range(1, 4):
        body += semantic(3 + i, 16 * i)
    p.write(FETCH, pairs(*body)), p.write(FS, 0, 0, 8 * len(body), FETCH, 4, 0, 0, 0), p.gx("SetFetchShader", FS)
    p.shown(("DrawEx", 5, 4, 0, 1)), p.shown(("DrawEx", 19, 4, 0, 1)), p.done("packed")


def geometry():
    """Each triangle becomes a point. The copy program reads it back from the ring. The reference
    moves on in the ring by itself after each vertex, so there is only one."""
    for kind in range(1):
        p = Scene(seed=kind)
        p.gx("SetShaderModeEx", 2, 20, 32, 19, 16, 18, 8), p.gx("SetPointSize", f=[4, 4]), p.gx("SetLineWidth", f=[2])
        p.write(EXPORT, pairs(CALL, store(0x26, 1), store(0x26, 2, base=4, end=True)))
        record = [0] * 77
        record[0], record[15:21], record[52:55], record[67] = 6, [0xFFFFFFFF, 4, 3, 4, 5, 6], [24, EXPORT, 2], 8
        p.write(VS, *record), p.gx("SetVertexShader", VS)
        emit = lambda first, code: [store(0x26, first), store(0x26, first + 1, base=4), (0, code << 23)]
        body = [(24, 3 << 23 | 5 << 10), *emit(4, 0x15), (0, 0x19 << 23)]
        body += [(0, 0)] * (24 - len(body))
        for i in range(3):
            body += [*fetch(159, 2 + 2 * i, channel=i), *fetch(159, 3 + 2 * i, 16, channel=i)]
        copy = [(4, 3 << 23 | 1 << 10), export(2, 0, 2), position(1), (0, 0), *fetch(159, 1), *fetch(159, 2, 16)]
        p.write(GEOMETRY, pairs(*body)), p.write(COPY, pairs(*copy))
        record = [0] * 44
        record[:9] = 10, kind, 2, 0, 4, 8, 0, 1, 0xFFFFFF07
        record[19:23], record[34] = [8 * len(body), GEOMETRY, 8 * len(copy), COPY], 8
        p.write(GS, *record), p.gx("SetGeometryShader", GS)
        p.gx("SetGeometryShaderInputRingBuffer", RINGS, 256), p.gx("SetGeometryShaderOutputRingBuffer", RINGS + 0x1000, 512)
        p.pixel(export(0, 0, 0, end=True), inputs=(7,)), p.spans.append((RINGS, 0x2000))
        p.shown(("DrawEx", 4, 9, 4, 1)), p.shown(("DrawEx", 5, 7, 20, 2)), p.done(f"geometry-{kind}")


def patches():
    p = Scene(depth=0)
    p.write(FETCH, pairs((3, 0), (6, 0), (0, 0x8A000000)))
    p.write(FS, 1, 0, 24, FETCH, 0, 0, 0, 0), p.gx("SetFetchShader", FS)
    body = [CALL, store(0x20, 2), export(2, 0, 2), position(2)]
    p.write(VERTEX, pairs(*body))
    record = [0] * 77
    record[0], record[3:5], record[15:19], record[49] = 8, [1, 0xFFFFFF07], [0xFFFFFFFF, 2, 3, 6], 1
    record[52:54], record[68:70] = [32, VERTEX], [1, 16]
    p.write(VS, *record), p.gx("SetVertexShader", VS), p.pixel(export(0, 0, 0, end=True), inputs=(7,))
    p.write(RECORD, 0x4000, STREAM, 16, 0, 0, 0, 0, STREAM + 0x8000), p.fill(STREAM, 0x55, 0x4000)
    p.gx("SetStreamOutBuffer", 0, RECORD), p.gx("SetStreamOutContext", 0, 0, 1), p.gx("SetStreamOutEnable", 1), p.spans.append((STREAM, 0x4000))
    for mode in range(3):
        for kind, count in ((2, 4), (4, 3), (19, 4)):
            p.gx("SetTessellation", mode, 0x80 | kind, 9), p.gx("SetMinTessellationLevel", f=[1.5 + mode]), p.gx("SetMaxTessellationLevel", f=[4.25])
            p.gx("SetStreamOutContext", 0, 0, 1), p.shown(("DrawEx", 0x80 | kind, count, 0, 1))
    p.done("patches")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--original", type=Path, required=True)
    parser.add_argument("--exe", type=Path, default=graphics.ROOT / "target/wii-u")
    parser.add_argument("--only", default="")
    parser.add_argument("--count", type=int, default=40, help="random programs of each kind")
    args = parser.parse_args()
    for group in (indices, packets, conditions, gates, streams, uniforms, packed, geometry, patches):
        group()
    states(args.count), textures(args.count)
    chosen = [(label, p.image(*ranges), limit, stop) for label, p, ranges, limit, stop in cases if args.only in label]
    sys.exit(0 if compare(args.exe.resolve(), args.original.resolve(), chosen) else 1)
