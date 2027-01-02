#!/usr/bin/env python3
"""Run random programs in compiled blocks and in the interpreter, and compare the whole reports."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import math
import os
from pathlib import Path
import random
import struct
import subprocess
import tempfile

from check import ENTRY, ROOT, differ, module
from program import load

DATA = 0x10000000
SAVED = DATA + 0xE000
SIZE = 0x10000
ARITHMETIC = [266, 10, 138, 40, 8, 136, 235, 491, 459]
ONE_SOURCE = [202, 234, 200, 232, 104]
LOGIC = [28, 60, 444, 412, 316, 476, 124, 284, 24, 536, 792]
LOADS, STORES = [32, 34, 40, 42], [36, 38, 44]
INDEXED = [23, 87, 279, 343, 151, 215, 407, 534, 790, 662, 918, 535, 599, 663, 727, 983, 55, 119, 311, 375, 183, 247, 439, 567, 631, 695, 759]
CONDITIONS = [257, 449, 193, 33, 289, 129, 417, 225]
FLOAT = [21, 20, 25, 18, 29, 28, 31, 30, 23]
PAIRED = [21, 20, 25, 18, 29, 28, 31, 30, 23, 12, 13, 14, 15, 10, 11]
SPECIAL = [0, 1 << 63, 0x3FF0000000000000, 0xBFF8000000000000, 0x7FF0000000000000, 0xFFF0000000000000, 0x7FF8000000000000,
           0x7FF4000000000001, 0xFFF8000000000123, 1, 0x000FFFFFFFFFFFFF, 0x36A0000000000000, 0x380FFFFFFFFFFFFF,
           0x47EFFFFFF0000000, 0x7FEFFFFFFFFFFFFF, 0x41DFFFFFFFC00000, 0xC1E0000000000000, 0x3FE0000000000000]


class Body:
    """Random instructions. r24 to r27 hold data addresses, r28 counts, r29 to r31 are left alone."""

    def __init__(self, dice, odd, status):
        self.dice, self.odd, self.status = dice, odd, status

    def target(self):
        return self.dice.randrange(3, 24)

    def source(self):
        return self.dice.randrange(3, 28)

    def base(self):
        return self.dice.randrange(24, 28)

    def low(self):
        return self.dice.choice([0, 1, 0xFFFF, 0x7FFF, 0x8000, self.dice.randrange(65536), self.dice.randrange(65536)])

    def integer(self):
        d, a, b = self.target(), self.source(), self.source()
        flags = self.dice.choice([0, 0, 0, 1, 1, 0x400, 0x401])
        return [self.dice.choice([
            lambda: 31 << 26 | d << 21 | a << 16 | b << 11 | self.dice.choice(ARITHMETIC) << 1 | flags,
            lambda: 31 << 26 | d << 21 | a << 16 | self.dice.choice(ONE_SOURCE) << 1 | flags,
            lambda: 31 << 26 | d << 21 | a << 16 | b << 11 | self.dice.choice([75, 11]) << 1 | flags & 1,
            lambda: 31 << 26 | a << 21 | d << 16 | b << 11 | self.dice.choice(LOGIC) << 1 | flags & 1,
            lambda: 31 << 26 | a << 21 | d << 16 | b << 11 | 824 << 1 | flags & 1,
            lambda: 31 << 26 | a << 21 | d << 16 | self.dice.choice([26, 954, 922]) << 1 | flags & 1,
            lambda: self.dice.choice([7, 8, 12, 13, 14, 15]) << 26 | d << 21 | a << 16 | self.low(),
            lambda: self.dice.choice(range(24, 30)) << 26 | a << 21 | d << 16 | self.low(),
            lambda: self.dice.choice([20, 21, 21, 23]) << 26 | a << 21 | d << 16 | self.dice.randrange(1 << 16),
        ])()]

    def compare(self):
        field, a, b = self.dice.randrange(8), self.source(), self.source()
        return [self.dice.choice([
            lambda: 31 << 26 | field << 23 | a << 16 | b << 11 | self.dice.choice([0, 32]) << 1,
            lambda: self.dice.choice([10, 11]) << 26 | field << 23 | a << 16 | self.low(),
            lambda: 19 << 26 | self.dice.randrange(1 << 15) << 11 | self.dice.choice(CONDITIONS) << 1,
            lambda: 19 << 26 | field << 23 | self.dice.randrange(8) << 18,
        ])()]

    def move(self):
        d, a = self.target(), self.source()
        return self.dice.choice([
            lambda: [0x7C000026 | d << 21],
            lambda: [0x7C000120 | a << 21 | self.dice.randrange(256) << 12],
            lambda: [0x7C0102A6 | d << 21],
            lambda: [0x7C0803A6 | a << 21],
            lambda: [0x7C0802A6 | d << 21],
            lambda: [0x7C0103A6 | a << 21],
            lambda: [0x7C0902A6 | d << 21],
            lambda: [0x7C0903A6 | a << 21],
            lambda: [0x7C000400 | self.dice.randrange(8) << 23],
            lambda: [0x7C0C42E6 | d << 21],
            lambda: [0x7C0D42E6 | d << 21],
        ])()

    def memory(self):
        d, base = self.target(), self.base()
        near = self.dice.randrange(256) if self.odd and self.dice.random() < 0.3 else self.dice.randrange(256) & ~3
        spread = self.dice.randrange(256)
        return self.dice.choice([
            lambda: [self.dice.choice(LOADS + STORES) << 26 | d << 21 | base << 16 | spread],
            lambda: [self.dice.choice(LOADS + STORES) + 1 << 26 | d << 21 | base << 16 | near],
            lambda: [self.dice.choice([48, 50, 52, 54]) + self.dice.randrange(2) << 26 | self.dice.randrange(32) << 21 | base << 16 | near],
            lambda: [0x38000000 | 23 << 21 | near, 31 << 26 | d << 21 | base << 16 | 23 << 11 | self.dice.choice(INDEXED) << 1],
            lambda: [self.dice.choice([56, 57, 60, 61]) << 26 | self.dice.randrange(32) << 21 | base << 16 | self.dice.randrange(16) << 12 | near],
            lambda: [47 << 26 | self.dice.randrange(16, 32) << 21 | base << 16 | near & ~3],
            lambda: [0xBF1F0400, 46 << 26 | self.dice.randrange(16, 24) << 21 | base << 16 | near & ~3, *load(31, SAVED), 0xBB1F0400],
            lambda: [31 << 26 | self.dice.randrange(3, 16) << 21 | base << 16 | self.dice.randrange(1, 32) << 11 | self.dice.choice([597, 725]) << 1],
            lambda: [31 << 26 | base << 16 | 1014 << 1, 32 << 26 | d << 21 | base << 16 | near & ~3],
            lambda: [31 << 26 | d << 21 | base << 11 | 20 << 1, *self.integer(), 31 << 26 | d << 21 | base << 11 | 150 << 1 | 1],
        ])()

    def operands(self, kinds):
        """Three sources and what to do. Fields without a use must be 0."""
        kind, (a, b, c) = self.dice.choice(kinds), (self.dice.randrange(32) for _ in range(3))
        return a << 16 | (0 if kind in (25, 12, 13) else b << 11) | (0 if kind in (21, 20, 18) else c << 6) | kind << 1

    def float(self):
        d, a, b = (self.dice.randrange(32) for _ in range(3))
        rc = self.status and self.dice.random() < 0.1
        return [self.dice.choice([
            lambda: 63 << 26 | d << 21 | self.operands(FLOAT) | rc,
            lambda: 59 << 26 | d << 21 | self.operands(FLOAT[:-1]) | rc,
            lambda: 59 << 26 | d << 21 | self.operands(FLOAT[:-1]) | rc,
            lambda: 4 << 26 | d << 21 | self.operands(PAIRED) | rc,
            lambda: 4 << 26 | d << 21 | self.operands(PAIRED) | rc,
            lambda: 4 << 26 | d << 21 | a << 16 | b << 11 | self.dice.choice([528, 560, 592, 624]) << 1 | rc,
            lambda: 4 << 26 | d << 21 | b << 11 | self.dice.choice([40, 72, 264, 136, 24, 26]) << 1 | rc,
            lambda: 4 << 26 | (d & 7) << 23 | a << 16 | b << 11 | self.dice.choice([0, 32, 64, 96]) << 1,
            lambda: 63 << 26 | d << 21 | b << 11 | self.dice.choice([40, 72, 264, 136, 12, 14, 15, 26]) << 1 | rc,
            lambda: 63 << 26 | (d & 7) << 23 | a << 16 | b << 11 | self.dice.choice([0, 32]) << 1,
            lambda: 63 << 26 | d << 21 | (583 << 1 | rc if self.status else b << 11 | 72 << 1),
            lambda: 59 << 26 | d << 21 | b << 11 | 24 << 1 | rc,
            lambda: 63 << 26 | self.dice.choice([28, 30, 31]) << 21 | self.dice.choice([38, 70, 70, 70] if self.status or self.odd else [70]) << 1,
        ])()]

    def straight(self):
        return self.dice.choices([self.integer, self.compare, self.move, self.memory, self.float], self.weights)[0]()

    def branch(self):
        """Pass over a few instructions, or call them."""
        inside = [w for _ in range(self.dice.randrange(1, 4)) for w in self.straight()]
        if self.dice.random() < 0.2 and not any(w & 0xFC1FFFFF == 0x7C0803A6 for w in inside):
            return [0x48000005 + 4, 0x48000000 | 4 * (len(inside) + 2), *inside, 0x4E800020]
        kind = self.dice.choice([4, 12, 12, 4, 16, 18, 0, 8, 20])
        return [16 << 26 | kind << 21 | self.dice.randrange(32) << 16 | 4 * (len(inside) + 1), *inside]

    def build(self):
        self.weights = [self.dice.random() + 0.05 for _ in range(5)]
        parts = [self.branch() if self.dice.random() < 0.25 else self.straight() for _ in range(self.dice.randrange(5, 60))]
        return [w for part in parts for w in part]


def program(dice, status):
    data = bytearray(dice.randbytes(SIZE))
    for at in range(0, 0x400, 8):
        if not status and dice.random() < 0.9:
            # Most registers start with singles, as in most programs.
            number = dice.choice([0.0, -0.0, 1.0, -1.0, 2.0 ** -126, 3e38, 1e-44, math.inf]) if dice.random() < 0.2 else dice.uniform(-1e3, 1e3)
            data[at:at + 8] = struct.pack(">d", struct.unpack(">f", struct.pack(">f", number))[0])
            continue
        data[at:at + 8] = struct.pack(">Q", dice.choice(SPECIAL) if dice.random() < 0.4 else dice.choice([
            struct.unpack(">Q", struct.pack(">d", dice.uniform(-1e3, 1e3)))[0], dice.getrandbits(64)]))
    kinds = [0, 0, 4, 5, 6, 7]
    code = [0x7FC802A6, *load(31, SAVED)]  # mflr r30
    for register in range(8):
        half = dice.choice(kinds) | (dice.randrange(64) << 8)
        code += [*load(3, half << 16 | dice.choice(kinds) | dice.randrange(64) << 8), 0x7C6003A6 | (896 + register & 31) << 16 | (896 + register >> 5) << 11]
    code += load(24, DATA)
    code += [0xC8180000 | register << 21 | 8 * register for register in range(32)]
    for register in range(3, 24):
        code += load(register, dice.choice([0, 1, 0xFFFFFFFF, 0x80000000, 0x7FFFFFFF, dice.getrandbits(32), dice.getrandbits(32), dice.randrange(64)]))
    code += load(28, dice.randrange(12, 40))
    start = len(code)
    # Misaligned doubles, multiples and reservations fault.
    odd = dice.random() < 0.1
    # Some only once the code is compiled.
    late = odd and dice.random() < 0.6
    for register in range(24, 28):
        at = dice.choice([0x1000 * dice.randrange(1, 12) - dice.randrange(1, 200), dice.randrange(0x400, 0xC000), 32 * dice.randrange(0x20, 0x600)])
        code += load(register, DATA + (at if odd and not late else at & ~3))
    if late:
        base = dice.randrange(24, 28)
        code += [0x2C1C0000 | dice.randrange(1, 4), 0x40820008, 0x38000000 | base << 21 | base << 16 | dice.randrange(1, 4)]
    if dice.random() < 0.06:
        # Sometimes the first turns are fine, and a later one leaves the data.
        code += [0x7C1C0000 | 25 << 21 | 28 << 11 | 266 << 1] if dice.random() < 0.5 else [*load(26, 0x0FFFFFF0)]
    code += Body(dice, odd and not late, status).build()
    code += [0x379CFFFF, 0x41820008, 0x48000000 | (4 * start - 4 * (len(code) + 2) & 0x03FFFFFC)]
    # Keep every register, and answer with a digest of all data.
    code += [0xBC7F0000, 0x7C000026, 0x901F0080, 0x7C0102A6, 0x901F0084, 0x7C0902A6, 0x901F0088]
    code += [0xD81F0100 | register << 21 | 8 * register for register in range(32)]
    code += [w for register in range(32) for w in (0x10000420 | register << 21 | register << 16 | register << 11, 0xD81F0200 | register << 21 | 8 * register)]
    code += [0xFC00048E if status else 0xFC000890, 0xD81F0300, 0x38600000, *load(5, DATA - 4), *load(6, SIZE // 4), 0x7CC903A6,
             0x84850004, 0x5463283E, 0x7C632278, 0x38630001 | 0x7F0, 0x4200FFF0, 0x7FC803A6, 0x4E800020]
    return module(code, payload=bytes(data))


def compare(exe, folder, seed, status):
    """Without `status` the program never looks at the result bits of FPSCR, and blocks do not keep them."""
    dice = random.Random(seed)
    path = folder / f"{seed}.rpx"
    path.write_bytes(program(dice, status))
    stops, compiled = [], 0
    for limit in [2_000_000, *(dice.randrange(300, 4000) for _ in range(4))]:
        reports = []
        for extra in (["--interpret"], ["--float-status"] if status else []):
            result = subprocess.run([exe, *(["wii-u"] if exe.name == "rewiind" else []), "run", path, "--application", "--max-cycles", str(limit), *extra], capture_output=True, text=True, timeout=60)
            assert result.stdout, (seed, limit, result.stderr)
            reports.append(json.loads(result.stdout))
        expected, actual = reports
        assert expected["translated"] == 0, seed
        differ(f"seed {seed}, limit {limit}", actual, expected)
        assert actual["translated"] + actual["fallback"] == expected["fallback"], (seed, limit)
        compiled += actual["translated"]
        stops.append(actual["stop"] + (" " + actual["fault"]["kind"] if actual["fault"] else ""))
    path.unlink()
    return stops[0], compiled


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/wii-u")
    parser.add_argument("--seed", type=int, default=0, help="the first seed")
    parser.add_argument("--count", type=int, default=400, help="half of them for each way to treat FPSCR")
    args = parser.parse_args()
    ends, compiled, wrong = {}, 0, 0
    with tempfile.TemporaryDirectory(dir=args.exe.resolve().parent) as folder, ThreadPoolExecutor(min(6, os.cpu_count() or 1)) as pool:
        jobs = [pool.submit(compare, args.exe.resolve(), Path(folder), args.seed + i, i % 2 == 0) for i in range(args.count)]
        for job in jobs:
            try:
                stop, count = job.result()
                ends[stop] = ends.get(stop, 0) + 1
                compiled += count
            except AssertionError as error:
                wrong += 1
                print(str(error)[:600])
    assert compiled or wrong, "nothing ran in blocks"
    print(f"{args.count - wrong} of {args.count} programs match {ends}, {compiled} instructions in blocks")
    raise SystemExit(wrong != 0)


if __name__ == "__main__":
    main()
