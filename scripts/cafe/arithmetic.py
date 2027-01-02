"""Scenes whose programs calculate, for gpu.py. A target is a grid of cells. Each has a program of its own, and each
pixel of a cell its own operands. Results are shown as colours, once from pixel programs and once from vertex programs."""
import random
import struct

from graphics import LIST, bits, little
import shaders
from shaders import CORNERS, QUERY, RECORD, SAMPLER, SAME, SURFACE, UNIFORM, Scene, export, position

WIDTH, HEIGHT, ACROSS, DOWN = 32, 24, 8, 6
CELLS = WIDTH * HEIGHT // (ACROSS * DOWN)
EACH = ACROSS * DOWN
A, B, C, RESULT = 4, 5, 6, 7
REGISTERS = 20
LONG = shaders.VIDEO + 0x304000  # room for a long vertex program


class Operand:
    def __init__(self, selector, channel=0, negative=0, relative=0, value=None):
        self.selector, self.channel, self.negative, self.relative, self.value = selector, channel, negative, relative, value

    def __neg__(self):
        return Operand(self.selector, self.channel, 1 - self.negative, self.relative, self.value)

    def code(self, literals):
        channel = self.channel
        if self.value is not None:
            if self.value not in literals:
                literals.append(self.value)
            channel = literals.index(self.value)
        return self.selector | self.relative << 9 | channel << 10 | self.negative << 12


def R(register, channel, relative=0):
    return Operand(register, channel, relative=relative)


def F(vector, channel, relative=0):
    """A constant from the file."""
    return Operand(256 + vector, channel, relative=relative)


def W(vector, channel, relative=0):
    """A constant from a window of a block."""
    return Operand(128 + vector, channel, relative=relative)


def L(value):
    return Operand(253, value=bits(value) if isinstance(value, float) else value & 0xFFFFFFFF)


def PV(channel):
    return Operand(254, channel)


PS, ZERO, ONE, ONE_INT, MINUS_INT, HALF = (Operand(s) for s in (255, 248, 249, 250, 251, 252))


def two(op, to, channel, a=ZERO, b=ZERO, absolute=0, scale=0, clamp=0, write=1, relative=0, update=0, index=0, want=0):
    """`update`: 1 changes the mask and 2 the predicate. `want` is 2 or 3 for a predicate that failed or passed."""
    return lambda literals: (a.code(literals) | b.code(literals) << 13 | index << 26 | want << 29,
                             absolute | update << 2 | write << 4 | scale << 5 | op << 7 | to << 21 | relative << 28 | channel << 29 | clamp << 31)


def three(op, to, channel, a, b, c, clamp=0, relative=0, index=0, want=0):
    return lambda literals: (a.code(literals) | b.code(literals) << 13 | index << 26 | want << 29,
                             c.code(literals) | (op & 31) << 13 | to << 21 | relative << 28 | channel << 29 | clamp << 31)


def scalar(op):
    return 0x61 <= op <= 0x6F or 0x73 <= op <= 0x79


def apply(op, to, channel, a=ZERO, b=ZERO, c=ZERO, **named):
    return three(op, to, channel, a, b, c, **named) if op >= 0x100 else two(op, to, channel, a, b, **named)


def every(op, to, *sources, **named):
    """An instruction for each channel, in one group or, for the scalar unit, in four."""
    rows = [apply(op, to, c, *[s(c) if callable(s) else s for s in sources], **named) for c in range(4)]
    return [[row] for row in rows] if scalar(op) else [rows]


def move(to, source):
    return [two(0x19, to, c, source(c)) for c in range(4)]


def assemble(group):
    literals = []
    rows = [list(row(literals)) for row in group]
    assert len(rows) <= 5 and len(literals) <= 4
    rows[-1][0] |= 1 << 31
    literals += [0] * (len(literals) % 2)
    return [*map(tuple, rows), *zip(literals[::2], literals[1::2])]


class Code:
    """A program of control pairs and clauses. `at` is the place of the next control pair."""

    def __init__(self):
        self.control, self.clauses = [], []

    @property
    def at(self):
        return len(self.control)

    def pair(self, a, b):
        self.control.append([a, b])
        return self.at - 1

    def flow(self, op, target=0, pop=0, condition=0, constant=0, count=0):
        return self.pair(target, op << 23 | count << 13 | condition << 8 | constant << 3 | pop)

    def aim(self, pair):
        """Let a control pair continue here."""
        self.control[pair][0] |= self.at

    def clause(self, rows, a, b):
        self.clauses.append((self.pair(a, b), rows))

    def alu(self, *groups, kind=8, windows=(0, 0), alternate=0):
        rows = []
        for i, group in enumerate(groups):
            more = assemble(group)
            if len(rows) + len(more) > 120:
                assert kind == 8 and not any(windows)
                self.alu(*groups[:i]), self.alu(*groups[i:])
                return
            rows += more
        self.clause(rows, windows[0], kind << 26 | len(rows) - 1 << 18 | alternate << 25 | windows[1])

    def data(self, op, *instructions):
        count = len(instructions) - 1
        self.clause([row for one in instructions for row in one], 0, op << 23 | (count & 7) << 10 | (count >> 3) << 19)

    def rows(self):
        out, at = [], self.at + 1 & ~1
        for pair, rows in self.clauses:
            self.control[pair][0] |= at + len(out)
            out += rows + [(0, 0)] * (len(rows) % 2)
        return [*map(tuple, self.control), *[(0, 0)] * (self.at % 2), *out]


def sample(op, unit, source, to, sampler=0, take=SAME, put=SAME, offset=(0, 0, 0), normal=7, bias=0):
    """Offsets count half texels. Coordinates without their bit in `normal` count texels."""
    x, y, z = (v & 31 for v in offset)
    return (op | unit << 8 | source << 16, to | put << 9 | (bias & 127) << 21 | normal << 28), (x | y << 5 | z << 10 | sampler << 15 | take << 20, 0)


def number(word):
    return struct.unpack(">f", struct.pack(">I", word))[0]


SIZES = {1: 1, 2: 1, 5: 2, 6: 2, 7: 2, 0x1D: 8, 0x1E: 8, 0x1F: 8, 0x20: 8, 0x22: 16, 0x23: 16, 0x2C: 3, 0x2D: 6, 0x2E: 6, 0x2F: 12, 0x30: 12}


def element(buffer, source, channel, to, offset=0, format=0x23, kind=0, swap=0, put=SAME):
    """A fetch from a buffer. `kind` holds the number format and the sign."""
    return (buffer << 8 | source << 16 | channel << 24 | SIZES.get(format, 4) - 1 << 26, to | put << 9 | format << 22 | kind << 28), (offset | swap << 16 | 1 << 19, 0)


def as_bits(code):
    """Every bit counts."""
    for shift in (16, 8):
        code.alu([two(0x71, RESULT + 1, c, R(RESULT, c), L(shift)) for c in range(4)], [two(0x32, RESULT, c, R(RESULT, c), PV(c)) for c in range(4)])
    code.alu([two(0x30, RESULT, c, R(RESULT, c), L(255)) for c in range(4)], *every(0x6D, RESULT, lambda c: R(RESULT, c)),
             [two(1, RESULT, c, R(RESULT, c), L(1 / 255)) for c in range(4)])


def as_float(code):
    """Any size fits. What is endless or no number counts as very large."""
    code.alu([two(4, RESULT, c, R(RESULT, c), L(1e30)) for c in range(4)], [two(3, RESULT, c, R(RESULT, c), L(-1e30)) for c in range(4)],
             [two(0, RESULT + 1, c, R(RESULT, c), ONE, absolute=1) for c in range(4)], *every(0x66, RESULT + 1, lambda c: R(RESULT + 1, c)),
             [two(1, RESULT, c, R(RESULT, c), R(RESULT + 1, c)) for c in range(4)], [three(0x110, RESULT, c, R(RESULT, c), HALF, HALF, clamp=1) for c in range(4)])


def as_is(code):
    pass


class Grid(Scene):
    """Each call of `cell` draws the next one with a program that leaves its value in RESULT."""

    def __init__(self, label, vertex=False, seed=1, **named):
        super().__init__(WIDTH, HEIGHT, depth=0, seed=seed, **named)
        self.label, self.in_vertex = label + "-vertex" * vertex, vertex
        self.bank = "Vertex" if vertex else "Pixel"
        self.exact = self.whole = True
        self.drawn, self.block, self.filled, self.control = 0, None, False, 0
        self.gx("SetShaderModeEx", 1, 48, 64, 0, 0, 200, 192), self.gx("SetPointSize", f=[1, 1])

    def operands(self, rows):
        """Three vectors of words for each pixel of a cell."""
        words = [word for row in rows for word in row]
        assert len(words) == 12 * EACH
        self.write(UNIFORM + 0x8000, *words), self.gx(f"Set{self.bank}UniformReg", 0, len(words), UNIFORM + 0x8000)

    def loop(self, which, count, start=0, step=0):
        self.write(RECORD, count | start << 12 | (step & 255) << 24), self.gx(f"Set{self.bank}UniformReg", which << 16 | 1020, 1, RECORD)

    def start(self):
        """The number of the pixel goes to r3.x and its operands to A, B and C."""
        x, y = ACROSS * (self.drawn % (WIDTH // ACROSS)), DOWN * (self.drawn // (WIDTH // ACROSS))
        code = Code()
        if self.in_vertex:
            code.alu([two(0x30, 3, 0, R(0, 0), L(ACROSS - 1)), two(0x71, 3, 1, R(0, 0), L(3))], [two(0x6C, 3, 0, R(3, 0))], [two(0x6C, 3, 1, R(3, 1))],
                     [three(0x110, 1, 0, R(3, 0), L(2 / WIDTH), L((2 * x + 1) / WIDTH - 1)), three(0x110, 1, 1, R(3, 1), L(-2 / HEIGHT), L(1 - (2 * y + 1) / HEIGHT)),
                      two(0x19, 1, 2, HALF), two(0x19, 1, 3, ONE)])
        else:
            code.alu([two(0x14, 3, 0, R(3, 0)), two(0x14, 3, 1, R(3, 1))], [two(0, 3, 0, R(3, 0), L(float(-x))), two(0, 3, 1, R(3, 1), L(float(-y)))])
        code.alu([three(0x110, 3, 0, R(3, 1), L(float(ACROSS)), R(3, 0))], [two(1, 3, 2, R(3, 0), L(3.0))])
        if self.block is None:
            code.alu([two(0x16, 0, 0, R(3, 2), write=0)], *[move(A + i, lambda c: F(i, c, 1)) for i in range(3)])
        else:
            code.alu([two(0x6B, 3, 2, R(3, 2))]), code.data(2, *[element(128 + self.block, 3, 2, A + i, 16 * i) for i in range(3)])
        return code

    def cell(self, body, show=as_bits):
        if self.drawn == 0:
            self.gx("QueryBegin", 0, QUERY)
        code = self.start()
        body(code), show(code)
        if self.in_vertex:
            for i in range(3):
                code.pair(*export(2, i, RESULT))
            code.pair(*position(1))
            self.vertex(whole=code.rows(), at=LONG, registers=REGISTERS), self.pixel(export(0, 0, 0, end=True))
            self.gx("DrawEx", 1, EACH, 0, 1)
        else:
            x, y = ACROSS * (self.drawn % (WIDTH // ACROSS)), DOWN * (self.drawn // (WIDTH // ACROSS))
            code.pair(*export(0, 0, RESULT, end=True))
            self.pixel(*code.rows(), place=1 << 8 | 3 << 10, control=self.control, registers=REGISTERS)
            self.gx("SetScissor", x, y, ACROSS, DOWN), self.gx("DrawEx", 6, 4, 0, 1)
        self.drawn += 1
        if self.drawn == CELLS:
            self.flush()

    def flush(self):
        if self.drawn:
            self.drawn = 0
            self.gx("QueryEnd", 0, QUERY), self.gx("SetScissor", 0, 0, WIDTH, HEIGHT), self.shown()

    def finish(self, share=0):
        """`share` of the texels may differ, for random programs alone."""
        self.exact = not share
        self.flush(), self.done(self.label, limit=100_000_000)


def floats(rng, wild=False):
    def one():
        kind = rng.random()
        if wild and kind < 0.5:
            return rng.choice([0x7F800000, 0xFF800000, 0x7FC00000, 0x7F7FFFFF, 0xFF7FFFFF, 0, 0x80000000, bits(1.0), bits(-1.0)])
        if kind < 0.15:
            return rng.choice([0, 0x80000000])
        if kind < 0.4:
            return bits(rng.randrange(-12, 13) / 2)
        return bits(rng.uniform(-8, 8) if kind < 0.9 else rng.uniform(-5e5, 5e5))
    rows = [[one() for _ in range(12)] for _ in range(EACH)]
    for row in rows:
        for c in range(4):
            row[4 + c] = row[c] if rng.random() < 0.2 else row[4 + c]
    return rows


def integers(rng, small=False):
    def one():
        kind = rng.random()
        if small or kind < 0.3:
            return rng.randrange(-5, 40) & 0xFFFFFFFF
        return rng.choice([0, 1, 0xFFFFFFFF, 0x80000000, 0x7FFFFFFF, 0x800000, 0x7FFFFF]) if kind < 0.5 else rng.getrandbits(32)
    rows = [[one() for _ in range(12)] for _ in range(EACH)]
    for row in rows:
        for c in range(4):
            row[4 + c] = row[c] if rng.random() < 0.2 else row[4 + c]
    return rows


def plain(op, **named):
    sources = [lambda c: R(A, c), lambda c: R(B, c), lambda c: R(C, c)]
    return lambda code: code.alu(*every(op, RESULT, *sources, **named))


def grids(label, rows, cells, seed=1):
    for vertex in (False, True):
        p = Grid(label, vertex, seed)
        p.operands(rows(random.Random(seed)))
        for body, show in cells:
            p.cell(body, show)
        p.finish()


def operations():
    some = lambda codes, show=as_bits, **named: [(plain(op, **named), show) for op in codes]
    grids("float-compares", floats, some([3, 4, 5, 6, *range(8, 16), *range(0x20, 0x24)]))
    grids("float-sums", floats, some([0, 1, 2, 0x10, 0x11, 0x12, 0x13, 0x14, 0x19, 0x15, 0x16, 0x6B, 0x79]))
    grids("float-wild", lambda rng: floats(rng, True), some([8, 9, 10, 11, 12, 13, 14, 15, 0x20, 0x21, 0x22, 0x23, 0x6B, 0x79, 0x118, 0x119, 0x11A])
          + some([0, 1, 3, 4, 5, 6, 0x10C, 0x110], as_float))
    grids("integer-sums", integers, some([*range(0x30, 0x3A), 0x5B, 0x5C, 0x73, 0x74, 0x75, 0x76, 0x18]))
    grids("integer-compares", integers, some([*range(0x3A, 0x40), 0x1E, 0x1F, *range(0x42, 0x46), 0x11C, 0x11D, 0x11E, 0x106]))
    grids("integer-rest", integers, some([0x6C, 0x6D, 0x70, 0x71, 0x72, 0x77, 0x78, 0x104, 0x105]))
    grids("integer-fields", lambda rng: integers(rng, True), some([0x70, 0x71, 0x72, 0x104, 0x105, 0x106, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F]))
    grids("counters", lambda rng: [[bits(rng.choice([0, 0, 1, 2, -1, 0.5])) for _ in range(12)] for _ in range(EACH)], some(range(0x24, 0x2C), as_float))
    grids("functions", floats, some([0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x6E, 0x6F], as_float))
    grids("three-operands", floats, some([0x107, *range(0x10C, 0x11B)], as_float))
    # A cube takes its face from the same vector in two orders.
    first, second = (2, 2, 0, 1), (1, 0, 2, 2)
    cube = lambda code: code.alu([two(0x52, RESULT, c, R(A, first[c]), R(A, second[c])) for c in range(4)])
    grids("reductions", floats, [*some([0x50, 0x51, 0x53], as_float), (cube, as_float), *some([0x50], as_float, scale=3), *some([0x51, 0x53], as_float, clamp=1)])


def modifiers():
    cells = []
    for op in (0, 1, 3):
        cells += [(plain(op, absolute=v & 3, scale=v % 4, clamp=v >> 2 & 1), as_float) for v in (1, 2, 3, 5)]
    turn = lambda op, signs, **named: lambda code: code.alu(*every(op, RESULT, *[(lambda c, r=r, s=s: -R(r, c) if s else R(r, c)) for r, s in zip((A, B, C), signs)], **named))
    cells += [(turn(0, (1, 0), scale=1), as_float), (turn(0x110, (1, 0, 1)), as_float), (turn(0x111, (0, 1, 0), clamp=1), as_float), (turn(0x119, (1, 1, 1)), as_float),
              (turn(0x19, (1,), absolute=1), as_float), (turn(0x66, (1,), scale=2), as_float), (turn(0x50, (1, 0)), as_float)]
    grids("float-modifiers", floats, cells)
    cells = [(turn(op, signs, absolute=both), as_bits) for op in (0x34, 0x36, 0x38, 0x30) for signs, both in (((1, 0), 0), ((0, 0), 3), ((1, 1), 1))]
    grids("integer-modifiers", integers, [*cells, (turn(0x11C, (0, 1, 1)), as_bits), (turn(0x104, (1, 0, 0)), as_bits)])


def paths():
    """Predicates, branches, loops and calls."""
    value = lambda v: [two(0x19, RESULT, c, L(v + c / 8)) for c in range(4)]
    test = lambda op=0x21, a=A, b=B, c=0, update=1: [two(op, RESULT + 2, 0, R(a, c), R(b, c), write=0, update=update)]
    more = lambda v: [two(0, RESULT, c, R(RESULT, c), L(v)) for c in range(4)]

    def predicated(code):
        code.alu(value(0.1), test(update=2), [two(0x19, RESULT, 0, R(A, 0), want=3), two(0x19, RESULT, 1, R(B, 1), want=2)],
                 [two(0x23, 9, 1, R(A, 1), R(B, 1), update=2, want=3)], [two(0, RESULT, c, PV(1), R(C, c), want=2 + c % 2) for c in range(4)])

    def branch(code):
        code.alu(value(0.1)), code.alu(test(), kind=9)
        jump = code.flow(10)
        code.alu(more(0.25)), code.aim(jump)
        other = code.flow(13, pop=1)
        code.alu(more(0.5)), code.flow(14, code.at + 1, pop=1), code.aim(other), code.alu(more(0.01))

    def short(code):
        code.alu(value(0.1)), code.alu(test(), kind=9), code.alu(more(0.25), kind=15), code.alu(more(0.5), kind=10), code.alu(more(0.01))

    def nested(code):
        code.alu(value(0.1)), code.alu(test(), kind=9), code.alu(more(0.1)), code.alu(test(c=1), kind=9), code.alu(more(0.2), kind=11), code.alu(more(0.05))
        code.flow(11, code.at + 1), code.alu(test(0x42, B, A, 2)), code.alu(more(0.3)), code.flow(13, code.at + 1), code.alu(more(0.4)), code.flow(14, code.at + 1, pop=1)

    def counted(op, leave, clause=False):
        def body(code):
            code.alu(value(0.0), [two(0x19, 9, 0, R(3, 0)), two(0x19, 9, 1, ZERO)])
            start = code.flow(op, constant=1)
            code.alu([two(0, RESULT, 0, R(RESULT, 0), L(0.05)), two(0, 9, 1, R(9, 1), ONE)], [two(0x6C, 9, 2, Operand(238))], [three(0x110, RESULT, 1, R(9, 2), L(0.01), R(RESULT, 1))])
            keep = [two(0x21, 9, 3, R(9, 0), R(9, 1), write=0, update=1)]
            if clause:
                code.alu(keep, kind=13 + leave)
            else:
                # Those that are done leave or go on, and the others add more.
                code.alu([two(0x22, 9, 3, R(9, 1), R(9, 0), write=0, update=1)], kind=9), code.flow(10, code.at + 3, pop=1)
                stop = code.flow(8 + leave)
                code.flow(14, code.at + 1, pop=1)
            code.alu([two(0, RESULT, 2, R(RESULT, 2), L(0.03))])
            if not clause:
                code.control[stop][0] = code.at
            code.flow(5, start + 1), code.aim(start), code.alu([two(0, RESULT, 3, R(RESULT, 3), L(0.02))])
        return body

    def twice(code):
        code.alu(value(0.0))
        outer = code.flow(4, constant=2)
        inner = code.flow(4, constant=3)
        code.alu([two(0x6C, 9, 0, Operand(238))], [three(0x110, RESULT, 0, PS, L(0.004), R(RESULT, 0))]), code.flow(5, inner + 1), code.aim(inner)
        code.alu([two(0x6C, 9, 0, Operand(238))], [three(0x110, RESULT, 1, PS, L(0.02), R(RESULT, 1))]), code.flow(5, outer + 1), code.aim(outer)

    def called(code):
        code.alu(value(0.1)), code.alu(test(), kind=9)
        call = code.flow(18, count=1)
        code.flow(14, code.at + 1, pop=1)
        again = code.flow(18, count=1)
        over = code.flow(10, condition=1)
        code.aim(call), code.aim(again), code.alu(more(0.1)), code.alu(test(c=1), kind=9), code.alu(more(0.3), kind=10), code.flow(20), code.aim(over)

    def asked(code):
        """Constants of one bit, of which the second is set."""
        code.alu(value(0.1))
        for bit, condition in ((1, 2), (1, 3), (0, 2), (0, 3)):
            code.flow(11, code.at + 1)
            jump = code.flow(10, pop=1, condition=condition, constant=bit)
            code.alu(more(0.05 * (1 + bit + condition))), code.flow(14, code.at + 1, pop=1), code.aim(jump)

    def spilled(code):
        """A test that counts keeps the mask, and a later clause gives it back."""
        code.alu(value(0.1), [two(0x6B, 9, 0, R(3, 0))]), code.alu([two(0x30, 9, 0, R(9, 0), ONE_INT)], [two(0x4A, 9, 1, ZERO, R(9, 0), update=1)]), code.alu(more(0.3), kind=10), code.alu(more(0.05))

    bodies = [predicated, branch, short, nested, twice, asked, spilled, called]
    bodies += [counted(op, leave, clause) for op in (4, 6, 7) for leave in (0, 1) for clause in (False, True) if op != 6 or leave]
    for vertex in (False, True):
        p = Grid("paths", vertex)
        p.operands(floats(random.Random(5))), p.loop(1, 9, 3, 2), p.loop(2, 3, 5, -1), p.loop(3, 4, 1, 3)
        p.write(LIST, 0xC0016B00, int(vertex), 2), p.gx("CallDisplayList", LIST, 12)
        for body in bodies:
            p.cell(body, as_float)
        p.finish()


def kills():
    p = Grid("kills")
    p.control = 1 << 6
    p.operands(floats(random.Random(6)))
    kill = lambda op, **named: lambda code: code.alu([two(0x19, RESULT, c, L(0.3 + c / 5)) for c in range(4)], [two(op, 0, 0, R(A, 0), R(B, 0), write=0, **named)])
    for op in (*range(0x2C, 0x30), 0x40, 0x41, *range(0x46, 0x4A)):
        p.cell(kill(op), as_is)

    def masked(code):
        code.alu([two(0x19, RESULT, c, L(0.3 + c / 5)) for c in range(4)]), code.alu([two(0x21, 9, 0, R(A, 0), R(B, 0), write=0, update=1)], kind=9), code.flow(24), code.flow(14, code.at + 1, pop=1)

    def conditional(code):
        code.alu([two(0x19, RESULT, c, L(0.3 + c / 5)) for c in range(4)], [two(0x21, 9, 0, R(A, 0), R(B, 0), write=0, update=2)], [two(0x2D, 0, 1, R(A, 1), R(B, 1), write=0, want=3)])

    p.cell(masked, as_is), p.cell(conditional, as_is), p.finish()


def places():
    """Relative registers and constants, results of the group before, and temporaries."""
    def read(mode):
        def body(code):
            code.alu(move(RESULT, lambda c: R(C, c)), [two(0x6B, 9, 0, R(3, 0))], [two(0x30, 9, c, R(9, 0), L(3 - c % 2)) for c in range(4)],
                     [two(0x18, 0, c, R(9, c), write=0) for c in range(4)], [two(0x19, RESULT, c, R(A, c, 1), index=mode) for c in range(4)])
        return body

    def write(code):
        code.alu([two(0x19, 10, c, L(10 + c / 8)) for c in range(4)], *[move(r, lambda c: R(A, c)) for r in (11, 12)],
                 [two(0x6B, 9, 0, R(3, 0))], [two(0x30, 9, 0, R(9, 0), L(3))], [two(0x18, 0, 0, R(9, 0), write=0)],
                 [two(0, 10, c, R(B, c), ONE, relative=1, index=0) for c in range(4)], [three(0x110, RESULT, c, R(10, c), L(0.5), R(11, c)) for c in range(4)])

    def constants(mode):
        def body(code):
            code.alu([two(0x6B, 9, 0, R(3, 0))], [two(0x58 + mode - 5, 0, 0, R(9, 0), write=0)] if mode > 4 else [two(0x18, 0, mode, R(9, 0), write=0)],
                     [two(0x19, RESULT, c, F(30 * c, c, 1), index=mode) for c in range(4)])
        return body

    def looped(code):
        code.alu(move(RESULT, lambda c: ZERO))
        start = code.flow(4, constant=1)
        code.alu([two(0, RESULT, c, R(RESULT, c), F(7, c, 1), index=4) for c in range(4)], [two(0, 10, c, R(RESULT, c), R(3, 0), relative=1, index=4) for c in range(4)])
        code.flow(5, start + 1), code.aim(start), code.alu([three(0x110, RESULT, c, R(12, c), HALF, R(14, c)) for c in range(4)])

    def previous(code):
        code.alu([two(0, 9, 0, R(A, 0), R(B, 0), write=0), two(0, 9, 1, R(A, 1), R(B, 1), write=0), two(1, 9, 2, R(A, 2), R(B, 2)), two(0x19, 9, 3, R(C, 3)), two(0x6A, 9, 3, L(2.0), write=0)],
                 [three(0x110, RESULT, c, PV(3 - c), PS, PV(c)) for c in range(4)], [two(0, 9, 0, PV(0), PV(1), write=0), two(0x19, 9, 0, PV(2), write=0)],
                 [two(0, RESULT, 1, PV(0), PS), two(0, RESULT, 2, PV(1), PV(3))])

    def swapped(code):
        code.alu([two(0x19, A, c, R(A, 3 - c)) for c in range(4)], [two(0x19, A, 0, R(B, 1)), two(0x19, B, 1, R(A, 0)), two(0x19, A, 2, R(A, 1))], [two(0, RESULT, c, R(A, c), R(B, c)) for c in range(4)])

    def temporaries(code):
        code.alu([two(0, 127 - c, c, R(A, c), R(B, c)) for c in range(4)], [two(1, RESULT, c, R(127 - c, c), R(C, c)) for c in range(4)], [two(0, RESULT, 0, R(127, 0), R(127, 1))])

    for vertex in (False, True):
        p = Grid("places", vertex)
        p.operands(floats(random.Random(7))), p.loop(1, 5, 0, 1)
        for body in (*[read(m) for m in range(4)], write, *[constants(m) for m in (0, 1, 2, 3, 5, 6)], looped, previous, swapped, temporaries):
            p.cell(body, as_float)
        p.finish()


def blocks():
    """Constants from blocks, by windows and by fetches."""
    def window(first, mode, second=0, inherit=False, relative=0, block=0, other=1):
        """The second window starts at selector 160."""
        def body(code):
            windows = (block << 22 | other << 26 | mode << 30, mode | first << 2 | second << 10)
            groups = [[two(0x6B, 9, 0, R(3, 0))], [two(0x30, 9, 0, R(9, 0), L(7))], [two(0x18, 0, 0, R(9, 0), write=0)]]
            use = [two(0, RESULT, c, W(3, c, relative), W(32 + 5 + c, 3 - c)) for c in range(4)]
            if inherit:
                code.alu(*groups, kind=12, windows=windows), code.alu(use)
            else:
                code.alu(*groups, use, windows=windows)
        return body

    def looped(code):
        code.alu(move(RESULT, lambda c: ZERO))
        start = code.flow(4, constant=1)
        code.alu([two(0, RESULT, c, R(RESULT, c), W(2, c)) for c in range(4)], windows=(3 << 30, 0)), code.flow(5, start + 1), code.aim(start)

    def fetched(buffer, **named):
        return lambda code: (code.alu([two(0x6B, 9, 0, R(3, 0))]), code.data(2, element(buffer, 9, 0, RESULT, **named)))

    for vertex in (False, True):
        p = Grid("blocks", vertex)
        rng = random.Random(8)
        p.loop(1, 5, 0, 1), p.gx("SetShaderModeEx", 0, 48, 64, 0, 0, 200, 192)
        p.write(UNIFORM, little(*[bits(rng.uniform(-4, 4)) for _ in range(4 * 160)]))
        p.gx(f"Set{p.bank}UniformBlock", 0, 2048, UNIFORM), p.gx(f"Set{p.bank}UniformBlock", 1, 512, UNIFORM + 0x300)
        p.block, table = 2, UNIFORM + 0x4000
        p.write(table, little(*[word for row in floats(rng) for word in row])), p.gx(f"Set{p.bank}UniformBlock", 2, 48 * EACH, table)
        for body in (window(0, 1), window(0, 2), window(1, 1, 1), window(0, 1, inherit=True), window(0, 1, relative=1), window(0, 2, relative=1, block=1, other=0), window(3, 2, 1), looped,
                     fetched(128), fetched(129), fetched(128, offset=8), fetched(128, offset=4, format=0x1E), fetched(128, format=0x0E), fetched(128, offset=12, put=3 | 2 << 3 | 5 << 6 | 4 << 9)):
            p.cell(body, as_float)
        p.finish()


def attributes():
    """Elements of every format, with the three kinds of numbers, signs and swaps."""
    p = Grid("attributes", True)
    p.operands(floats(random.Random(9))), p.write(CORNERS + 0x2000, random.Random(9).randbytes(0x800))
    for i, stride in enumerate((16, 20, 18, 7)):
        p.gx("SetAttribBuffer", i, 0x400, stride, CORNERS + 0x2000)
    forms = [(f, k, s) for f in (0x01, 0x07, 0x1A, 0x05, 0x0F, 0x1F, 0x2C, 0x2D) for k in (0, 4, 1, 5, 2, 6) for s in (0,)]
    forms += [(f, k, s) for f in (0x0D, 0x1D, 0x22, 0x2F) for k in (1, 5, 2) for s in (0, 2)] + [(f, 0, s) for f in (0x0E, 0x1E, 0x23, 0x30) for s in (0, 1, 2)]
    forms += [(f, 0, s) for f in (0x06, 0x10, 0x20, 0x2E) for s in (0, 1)] + [(f, k, 2) for f in (0x19, 0x1B) for k in (0, 1, 2)] + [(0x19, 5, 0), (0x19, 6, 0), (0x16, 0, 0), (0x16, 0, 2), (0x02, 0, 0), (0x02, 1, 0)]
    for i, (form, kind, swap) in enumerate(forms):
        # Words need an even place.
        which, offset = (i % 2, i % 3 * 4) if SIZES.get(form, 4) % 4 == 0 else (i % 4, i % 5)
        body = lambda code: (code.alu([two(0x6B, 9, 0, R(3, 0))]), code.data(2, element(160 + which, 9, 0, RESULT, offset, form, kind, swap)))
        p.cell(body, as_bits if kind & 3 else as_float)
    p.finish()


PICTURE = shaders.VIDEO + 0x400000
KINDS = {"line": dict(dim=0, height=1), "flat": dict(dim=1), "deep": dict(dim=2, depth=5), "cube": dict(dim=3, depth=6, height=16), "lines": dict(dim=4, height=1, depth=5), "layers": dict(dim=5, depth=5)}


def picture(p, form, kind="flat", width=16, height=12, mips=1, mode=4, usage=1, unit=1, data=None, **named):
    at = PICTURE + 0x20000 * unit
    size = {"height": height, **KINDS[kind]}
    height = size.pop("height")
    # All formats look at the same bytes.
    if data or not p.filled:
        p.filled = True
        p.write(at, data or random.Random(unit).randbytes(0x3000)), p.write(at + 0x10000, random.Random(unit + 1).randbytes(0x2000)), p.gx("Invalidate", 0x40, at, 0x20000)
    p.texture(SURFACE, width, height, form, mode, at, mips=mips, mip_base=at + 0x10000 if mips > 1 else 0, layers=size.get("depth", 1) if kind != "deep" else 1, usage=usage, **size, **named)
    p.gx(f"Set{p.bank}Texture", SURFACE, unit)


def sampler(p, clamp=(0, 0, 0), mag=0, small=0, mip=0, border=0, lod=(0, 4, 0), compare=None, depth=0):
    p.gx("InitSampler", SAMPLER, 0, 0), p.gx("InitSamplerClamping", SAMPLER, *clamp), p.gx("InitSamplerXYFilter", SAMPLER, mag, small, 0), p.gx("InitSamplerZMFilter", SAMPLER, depth, mip)
    p.gx("InitSamplerLOD", SAMPLER, f=list(lod)), p.gx("InitSamplerBorderType", SAMPLER, border)
    if compare is not None:
        p.gx("InitSamplerDepthCompare", SAMPLER, compare)
    p.gx(f"Set{p.bank}Sampler", SAMPLER, 2), p.gx(f"Set{p.bank}SamplerBorderColor", 2, f=[1, 1, 1, 1])


def texels(rng, width=16, height=12, layers=5, levels=1):
    """Whole places, some of them outside."""
    rows = []
    for _ in range(EACH):
        rows.append([v & 0xFFFFFFFF for v in (rng.randrange(-1, width + 1), rng.randrange(-1, height + 1), rng.randrange(-1, layers + 1), rng.randrange(levels))] + [0] * 8)
    return rows


def spots(rng, width=16, height=12, layers=5, levels=1, inside=False, near=0.3):
    """Places that are not too close to the border of two texels, in A for all sizes in one and in B in texels."""
    rows = []
    for _ in range(EACH):
        low, high = (0, 1) if inside else (-1, 2)
        x, y, z = (rng.randrange(low * n, high * n) + 0.5 + rng.uniform(-near, near) for n in (width, height, layers))
        level = rng.randrange(levels)
        rows.append([*map(bits, (x / width, y / height, z / layers, level, x, y, z, level)), *map(bits, (rng.uniform(1.02, 1.98), rng.uniform(1.02, 1.98), rng.randrange(6), rng.random()))])
    return rows


def fetched(op, source=A, **named):
    return lambda code: code.data(1, sample(op, 1, source, RESULT, 2, **named))


def loads():
    """Single texels of every format and kind."""
    forms = [0x01, 0x101, 0x201, 0x301, 0x05, 0x105, 0x205, 0x305, 0x806, 0x07, 0x107, 0x207, 0x307, 0x08, 0x0A, 0x0B, 0x0C, 0x10D, 0x30D, 0x80E, 0x0F, 0x10F, 0x20F, 0x30F, 0x810, 0x816,
             0x19, 0x119, 0x219, 0x319, 0x1A, 0x11A, 0x21A, 0x31A, 0x41A, 0x1B, 0x11B, 0x11D, 0x31D, 0x81E, 0x1F, 0x11F, 0x21F, 0x31F, 0x820, 0x122, 0x322, 0x823, 0x31, 0x431, 0x32, 0x432, 0x33, 0x433, 0x34, 0x234, 0x35, 0x235]
    p = Grid("loads")
    p.operands(texels(random.Random(10)))
    for i, form in enumerate(forms):
        picture(p, form, mode=(4, 2, 1)[i % 3])
        p.cell(fetched(3), as_bits if form >> 8 in (1, 3) else as_float)
    p.finish()
    for vertex in (False, True):
        p = Grid("kinds", vertex)
        for kind in KINDS:
            picture(p, 0x1A, kind, mips=1 if kind == "line" else 3)
            p.operands(texels(random.Random(11), levels=1 if kind == "line" else 4))
            p.cell(fetched(3), as_float), p.cell(fetched(3, offset=(2, -2, 2)), as_float), p.cell(fetched(4, put=3 | 0 << 3 | 1 << 6 | 2 << 9), as_bits)
        p.finish()
    p = Grid("selected")
    p.operands(texels(random.Random(12))), picture(p, 0x1A, swizzle_map=0x02010005)
    p.cell(fetched(3), as_float), p.cell(fetched(3, put=2 | 4 << 3 | 5 << 6 | 1 << 9), as_float), p.cell(fetched(3, take=1 | 0 << 3 | 4 << 6 | 4 << 9), as_float)
    p.cell(lambda code: (code.alu(move(RESULT, lambda c: HALF)), code.data(1, sample(3, 1, A, RESULT, 2, put=7 | 0 << 3 | 7 << 6 | 1 << 9))), as_float)
    p.cell(fetched(3, take=5 | 5 << 3 | 4 << 6 | 4 << 9), as_float), picture(p, 0x11A, swizzle_map=0x05040302), p.cell(fetched(3), as_bits)
    p.cell(lambda code: code.data(1, sample(3, 9, A, RESULT, 2)), as_float), p.cell(lambda code: code.data(1, sample(4, 9, A, RESULT, 2, put=5 | 0 << 3 | 1 << 6 | 2 << 9)), as_bits)
    # Each fetch of a clause sees what the one before wrote.
    chain = lambda code: (code.data(1, sample(3, 1, A, A, 2, put=4 | 0 << 3 | 1 << 6 | 4 << 9), sample(3, 1, A, RESULT, 2)))
    small = bytes(random.Random(13).randrange(12) for _ in range(0x3000))
    picture(p, 0x11A, data=small), p.cell(chain, as_bits), p.finish()


def samples():
    """Chosen levels, filters, edges, offsets and gradients."""
    for vertex in (False, True):
        p = Grid("edges", vertex)
        p.operands(spots(random.Random(14))), picture(p, 0x1A)
        for clamp in range(8):
            sampler(p, (clamp, clamp, clamp), border=3), p.cell(fetched(0x13), as_float)
        for border, clamp in ((0, 6), (1, 6), (2, 6), (3, 7), (3, 4), (3, 5)):
            sampler(p, (clamp, 6, 0), 1, 1, border=border), p.cell(fetched(0x13), as_float)
        sampler(p, (2, 1, 0)), p.cell(fetched(0x13, source=B, normal=0), as_float), p.cell(fetched(0x13, source=B, normal=0, offset=(2, -4, 0)), as_float)
        p.finish()
        p = Grid("samples", vertex)
        p.operands(spots(random.Random(15), levels=3))
        for kind in ("line", "flat", "deep", "layers", "lines"):
            picture(p, 0x1A, kind, mips=1 if kind == "line" else 3)
            # Layers count from zero, whatever the size.
            source = (lambda code: code.alu([two(0x19, A, {"layers": 2, "lines": 1}[kind], R(B, 2))])) if kind in ("layers", "lines") else as_is
            sampler(p, (2, 2, 2), mip=1), p.cell(lambda code: (source(code), fetched(0x11)(code)), as_float)
            sampler(p, (0, 0, 2), 1, 1, mip=1, depth=int(kind == "deep")), p.cell(lambda code: (source(code), fetched(0x11)(code)), as_float)
        picture(p, 0x1A, mips=3), sampler(p, (0, 0, 0), 1, 1, mip=2, lod=(0.5, 1.5, 0.25))
        p.cell(fetched(0x11), as_float)
        # Apple's GPUs forget an offset in smaller levels that repeat and whose size is no power of two.
        sampler(p, (2, 2, 0), 1, 1, mip=2, lod=(0.5, 1.5, 0.25)), p.cell(fetched(0x11, offset=(2, 4, 0)), as_float)
        # Half an offset is one of the first level, whichever is sampled.
        sampler(p, (0, 0, 0), 1, 1), p.cell(fetched(0x11, offset=(1, -1, 0)), as_float)
        sampler(p, (2, 2, 2)), p.cell(fetched(0x11, source=B, normal=2), as_float)
        picture(p, 0x1A, "cube"), sampler(p, (2, 2, 2)), p.cell(fetched(0x13, source=C), as_float)
        p.finish()
        p = Grid("gathers", vertex)
        # A gather takes the four texels around a place, so the places are near the corners of texels.
        rows = spots(random.Random(16))
        for form in (0x1A, 0x80E, 0x01):
            p.operands([[bits(number(v) + d) if i < 2 else v for i, (v, d) in enumerate(zip(row, (0.5 / 16, 0.5 / 12, *[0] * 10)))] for row in rows])
            picture(p, form), sampler(p, (2, 0, 0)), p.cell(fetched(0x0F), as_float), p.cell(fetched(0x0F, offset=(4, -2, 0)), as_float), p.cell(fetched(0x0F, put=3 | 2 << 3 | 1 << 6 | 0 << 9), as_float)
        p.finish()
        p = Grid("comparisons", vertex)
        p.operands([[*row[:3], bits(random.Random(i).random()), *row[4:]] for i, row in enumerate(spots(random.Random(17), inside=True))])
        values = random.Random(18)
        for form, data in ((0x80E, little(*[bits(values.random()) for _ in range(0xC00)])), (0x05, None), (0x11, None)):
            picture(p, form, data=data, usage=5)
            for compare in (1, 4, 6) if form != 0x80E else range(8):
                sampler(p, (2, 2, 2), compare=compare), p.cell(fetched(0x1B), as_float)
            # The stencil stays behind in software alone.
            p.cell(fetched(0x13, put=0 | 5 << 3 | 4 << 6 | 0 << 9), as_float)
        p.finish()
    p = Grid("gradients")
    p.operands(spots(random.Random(19))), picture(p, 0x1A, mips=3)
    slope = lambda across, down: lambda code: code.alu([two(0x19, 10, 0, L(across / 16)), two(0x19, 10, 1, ZERO), two(0x19, 10, 2, ZERO)], [two(0x19, 11, 0, ZERO), two(0x19, 11, 1, L(down / 12)), two(0x19, 11, 2, ZERO)])
    for across, down in ((1, 1), (2, 2), (4, 1), (1, 4), (0, 0), (8, 8)):
        sampler(p, (0, 0, 0), mip=1)
        p.cell(lambda code: (slope(across, down)(code), code.data(1, sample(0x0B, 0, 10, 0), sample(0x0C, 0, 11, 0), sample(0x14, 1, A, RESULT, 2))), as_float)
    for op in (7, 8):
        p.cell(lambda code: (code.alu([two(0x19, 10, 0, R(3, 0)), two(1, 10, 1, R(3, 0), L(0.25)), two(1, 10, 2, R(3, 1), R(3, 1)), two(0x19, 10, 3, ONE)]), code.data(1, sample(op, 0, 10, RESULT))), as_float)
    # Level by the change from pixel to pixel: two texels for each across and eight rows further down.
    for op, bias in ((0x10, 0), (0x12, 16), (0x12, -16)):
        p.cell(lambda code: (code.alu([three(0x110, 10, 0, R(3, 0), L(2 / 16), L(1 / 32)), three(0x110, 10, 1, R(3, 1), L(2 / 12), L(1 / 24))]), code.data(1, sample(op, 1, 10, RESULT, 2, bias=bias))), as_float)
    p.finish()


def programs(count):
    """Random programs over four vectors of floats and four of integers. Rounding differs a little, so a float only
    reaches what jumps, such as a fraction, while it is small, and never turns into bits that count."""
    for seed in range(count):
        rng = random.Random(3000 + seed)
        p = Grid(f"program-{seed}", seed % 3 == 2, seed)
        rows = floats(rng)
        for row, other in zip(rows, integers(rng)):
            row[:8], row[8:] = [bits(rng.uniform(-3, 3)) for _ in range(8)], other[:4]
        p.operands(rows), p.loop(1, rng.randrange(1, 5), rng.randrange(4), rng.randrange(-1, 3))
        for _ in range(CELLS):
            whole = rng.random() < 0.4
            p.cell(written(rng, whole), as_bits if whole else as_float)
        p.finish(0.03)


def written(rng, result):
    """One random program. Registers from 8 hold floats and from 12 integers."""
    FLOATS, WHOLE, KEPT = 8, 12, 4
    source = lambda: -R(rng.randrange(FLOATS, FLOATS + KEPT), rng.randrange(4)) if rng.random() < 0.3 else R(rng.randrange(FLOATS, FLOATS + KEPT), rng.randrange(4))
    given = lambda: rng.choice([R(A, rng.randrange(4)), R(B, rng.randrange(4)), L(rng.uniform(-2, 2)), HALF, ONE])
    whole = lambda: rng.choice([R(rng.randrange(WHOLE, WHOLE + KEPT), rng.randrange(4))] * 3 + [R(C, rng.randrange(4)), L(rng.getrandbits(32)), MINUS_INT, ONE_INT])

    def group():
        to, wholes = rng.randrange(KEPT), rng.randrange(WHOLE, WHOLE + KEPT)
        want = rng.choice([0, 0, 0, 2, 3])
        kind = rng.random()
        if kind < 0.1:
            op = rng.choice([0x50, 0x51, 0x53])
            return [two(op, FLOATS + to, c, source(), R(A, rng.randrange(4)), clamp=1, write=int(rng.random() < 0.7)) for c in range(4)]
        if kind < 0.2:
            return [two(rng.choice([0x20, 0x21, 0x22, 0x23]), 0, 0, given(), R(A, rng.randrange(4)), write=0, update=2)]
        if kind < 0.3:
            return [two(rng.choice([0x6E, 0x6F, 0x6A, 0x61, 0x66, 0x69]), FLOATS + to, rng.randrange(4), given(), clamp=1, want=want)]
        if kind < 0.35:
            return [two(0x6D, FLOATS + to, rng.randrange(4), whole(), scale=3, clamp=1)]
        if kind < 0.45:
            return [two(rng.choice([0x73, 0x74, 0x75, 0x76]), wholes, rng.randrange(4), whole(), whole(), want=want)]
        rows = []
        for c in range(4):
            if rng.random() < 0.2 and (rows or c < 3):
                continue
            one = rng.random()
            if one < 0.35:
                rows.append(two(rng.choice([0, 1, 2, 3, 4, 5, 6]), FLOATS + to, c, source(), source(), absolute=rng.randrange(4) * (rng.random() < 0.3), scale=rng.randrange(4), clamp=1, want=want))
            elif one < 0.5:
                rows.append(three(rng.choice([0x110, 0x112, 0x114, 0x117]), FLOATS + to, c, source(), R(A, c), source(), clamp=1, want=want))
            elif one < 0.6:
                rows.append(two(rng.choice([0x10, 8, 9, 10, 11, 0x14]), FLOATS + to, c, R(A, rng.randrange(4)), R(B, rng.randrange(4)), want=want))
            elif one < 0.7:
                rows.append(three(rng.choice([0x118, 0x119, 0x11A]), FLOATS + to, c, R(A, rng.randrange(4)), source(), source(), want=want))
            elif one < 0.8:
                rows.append(three(rng.choice([0x104, 0x105, 0x106, 0x11C, 0x11D, 0x11E]), wholes, c, whole(), R(C, c), R(wholes, c), want=want))
            elif one < 0.85:
                rows.append(two(rng.choice([12, 13, 14, 15]), wholes, c, R(A, rng.randrange(4)), R(B, rng.randrange(4)), want=want))
            else:
                rows.append(two(rng.choice([*range(0x30, 0x40), 0x70, 0x71, 0x72]), wholes, c, whole(), R(wholes, rng.randrange(4)), absolute=int(rng.random() < 0.1), want=want))
        return rows

    def body(code):
        code.alu(*[move(r, lambda c, r=r: R((A, B)[r % 2], (c + r) % 4)) for r in range(FLOATS, FLOATS + KEPT)], *[move(r, lambda c, r=r: R(C, (c + r) % 4)) for r in range(WHOLE, WHOLE + KEPT)])
        check = lambda update: [two(rng.choice([0x20, 0x21, 0x22, 0x23]), 0, 0, given(), R(B, rng.randrange(4)), write=0, update=update)]
        some = lambda: [limited(group) for _ in range(rng.randrange(1, 5))]
        for _ in range(rng.randrange(2, 5)):
            kind = rng.random()
            if kind < 0.3:
                code.alu(*some())
            elif kind < 0.5:
                code.alu(*some(), check(1), kind=9), code.alu(*some(), kind=10)
            elif kind < 0.75:
                code.alu(check(1), kind=9), code.alu(*some(), kind=15), code.alu(*some(), kind=10)
            else:
                start = code.flow(rng.choice([4, 7]), constant=1)
                code.alu(*some())
                if rng.random() < 0.6:
                    code.alu(*some(), check(1), kind=rng.choice([13, 14]))
                code.alu(*some()), code.flow(5, start + 1), code.aim(start)
        code.alu(move(RESULT, lambda c: R((WHOLE if result else FLOATS) + c, c)))

    return body


def limited(group):
    """A group holds four literals at most."""
    while True:
        rows, literals = group(), []
        for row in rows:
            row(literals)
        if rows and len(literals) <= 4:
            return rows


SCENES = (operations, modifiers, paths, kills, places, blocks, attributes, loads, samples)
