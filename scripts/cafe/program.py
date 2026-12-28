"""Assemble service call sequences and compare their reports between the Wii U runners."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile

from check import ENTRY, ROOT, differ, missing, module

DATA = 0x10000000
LOG = DATA + 0x8000
EVENTS = 0x7000
POOL = 0x6800
SLOTS = {}
for _row in re.finditer(r'address: (0x\w+), module: "(\w+)", symbol: "(\w+)"', (ROOT / "blood/pkg/cafe/names.blood").read_text()):
    SLOTS[f"{_row[2]}:{_row[3]}"] = int(_row[1], 16)
    SLOTS.setdefault(_row[3], int(_row[1], 16))
SLOTS.update(MEMAllocFromDefaultHeap=0x01000100, MEMAllocFromDefaultHeapEx=0x01000104, MEMFreeToDefaultHeap=0x01000108)


class Result:
    """The logged result of an earlier step, plus a distance."""

    def __init__(self, index, distance=0):
        self.index, self.distance = index, distance

    def __add__(self, distance):
        return Result(self.index, self.distance + distance)


class Program:
    def __init__(self, data=b"", size=0x10000):
        self.code = [0x7FC802A6, *load(31, LOG + 0x8000)]  # mflr r30
        self.data = bytearray(data.ljust(size, b"\0"))
        self.steps = 0
        self.events = False
        self.pool = []

    def put(self, offset, *values):
        """Place words or bytes in the initial data."""
        for value in values:
            value = value if isinstance(value, bytes) else struct.pack(">I", value & 0xFFFFFFFF)
            self.data[offset:offset + len(value)] = value
            offset += len(value)
        return self

    def value(self, register, value):
        if isinstance(value, Result):
            self.code.append(0x80000000 | register << 21 | 31 << 16 | (value.index * 4 - 0x8000) & 0xFFFF)
            if value.distance:
                self.code += [0x3C000000 | register << 21 | register << 16 | (value.distance + 0x8000 >> 16) & 0xFFFF,
                              0x38000000 | register << 21 | register << 16 | value.distance & 0xFFFF]
        else:
            self.code += load(register, value)

    def keep(self):
        assert self.steps < 0x2000 - 1
        self.code.append(0x90000000 | 3 << 21 | 31 << 16 | (self.steps * 4 - 0x8000) & 0xFFFF)
        self.steps += 1
        return Result(self.steps - 1)

    def call(self, target, *args, floats=()):
        """Call a service by name or slot and log r3."""
        for i, value in enumerate(floats):
            if value not in self.pool:
                self.put(POOL + 8 * len(self.pool), struct.pack(">d", value))
                self.pool.append(value)
            self.code += [*load(12, DATA + POOL + 8 * self.pool.index(value)), 0xC80C0000 | i + 1 << 21]
        for i, value in enumerate(args):
            self.value(3 + i, value)
        self.code.append(0x48000003 | (SLOTS[target] if isinstance(target, str) else target))
        return self.keep()

    def poke(self, at, value):
        self.value(11, at)
        self.value(12, value)
        self.code.append(0x918B0000)
        return self

    def peek(self, at):
        self.value(3, at)
        self.code.append(0x80630000)
        return self.keep()

    def second(self):
        """Log r4 of the last call."""
        self.code.append(0x7C832378)
        return self.keep()

    def routine(self, build=lambda p: None, result=None, tag=0):
        """Place a guest callback here. It records its arguments, core and tag, then runs the steps."""
        if not self.events:
            self.events = True
            self.put(EVENTS, DATA + EVENTS + 4)
        start = len(self.code)
        self.code += [0, 0x7FA802A6, *load(31, LOG + 0x8000), *load(11, DATA + EVENTS), 0x818B0000, 0x906C0000, 0x908C0004,  # mflr r29
                      0x7D4FFAA6, 0x914C0008, *load(10, tag), 0x914C000C, 0x398C0010, 0x918B0000]
        build(self)
        if result is not None:
            self.value(3, result)
        self.code += [0x7FA803A6, 0x4E800020]
        self.code[start] = 0x48000000 | 4 * (len(self.code) - start)
        return ENTRY + 4 * start + 4

    def digest(self, *ranges):
        """Code that returns a digest of the log and of these (address, bytes) ranges."""
        code = [0x38600000]
        for at, size in [(LOG, self.steps * 4), *([(DATA + EVENTS, 0x1000)] if self.events else []), *ranges]:
            if not size:
                continue
            code += [*load(5, at - 4), *load(6, size // 4), 0x7CC903A6,  # mtctr r6
                     0x84850004, 0x5463283E, 0x7C632278, 0x38630001 | 0x7F0, 0x4200FFF0]
        return [*code, 0x7FC803A6, 0x4E800020]

    def image(self, *ranges, **options):
        return module([*self.code, *self.digest(*ranges)], payload=bytes(self.data), **options)


def load(register, value):
    value &= 0xFFFFFFFF
    return [0x3C000000 | register << 21 | value >> 16, 0x60000000 | register << 21 | register << 16 | value & 0xFFFF]


def execute(exe, path, limit, extra=()):
    report = path.with_suffix("." + exe.name + ".json")
    command = [exe, "run", path, "--application", "--max-cycles", str(limit), *extra]
    if exe.name != "wii-u":
        command += ["--report", report]
    else:
        # The reference has pads and pictures in step.
        command += ["--sample-phase", "0"]
    result = subprocess.run(command, capture_output=True, text=True, timeout=60)
    if exe.name != "wii-u":
        assert report.exists(), (path.parent.name, result.stderr)
        execution = json.loads(report.read_text())["wii_u"]["execution"]
        assert execution, (path.parent.name, result.stderr)
        return execution
    assert result.stdout, (path.parent.name, result.returncode, result.stderr)
    return json.loads(result.stdout)


def compare(exe, original, cases):
    """Run (name, image, cycle limit, expected stop or None, options) cases in both runners. Every failure is listed."""
    target = ROOT / "target"
    target.mkdir(exist_ok=True)
    failures = []
    with tempfile.TemporaryDirectory(dir=target) as folder:
        def one(case):
            name, image, limit, stop, *extra = case
            # The reference refuses a folder that changes while it reads.
            path = Path(folder) / name / "Test.rpx"
            path.parent.mkdir()
            if isinstance(image, dict):
                # An extracted title.
                path = path.parent / "title"
                for member, data in image.items():
                    (path / member).parent.mkdir(parents=True, exist_ok=True)
                    (path / member).write_bytes(data)
            else:
                path.write_bytes(image)
            try:
                actual, expected = execute(exe, path, limit, *extra), execute(original, path, limit, *extra)
                shared = actual.get("media", {})
                missing.update(f"media.{k}" for k in expected.get("media", {}) if k not in shared)
                if "media" in expected:
                    expected["media"] = {k: v for k, v in expected["media"].items() if k in shared}
                differ(name, actual, expected)
                kind = (expected.get("fault") or {}).get("kind", expected["stop"])
                assert stop in (None, kind), (name, "stopped with", expected.get("fault") or expected["stop"])
            except (AssertionError, subprocess.TimeoutExpired) as error:
                return str(error)[:1500]
            finally:
                shutil.rmtree(path) if path.is_dir() else path.unlink()
            return None

        with ThreadPoolExecutor(min(4, os.cpu_count() or 1)) as pool:
            failures = [f for f in pool.map(one, cases) if f]
    for failure in failures:
        print("FAIL", failure)
    print("Report sections the reference has and this build does not:", ", ".join(sorted(missing)) or "none")
    print(f"{len(cases) - len(failures)} of {len(cases)} programs match")
    return not failures
