"""Compare content files, saves, temporary folders and file callbacks with the reference build."""
import argparse
from pathlib import Path
import random
import struct
import sys

from check import ROOT
from program import DATA, Program, compare

TEXT, OUT, ROUTE = DATA + 0x100, DATA + 0x5000, DATA + 0x5600
CLIENTS = [DATA + 0x10000 + 0x1800 * i for i in range(3)]
BLOCKS = [DATA + 0x15000 + 0xB00 * i for i in range(6)]
QUEUE, MESSAGES = DATA + 0x1A000, DATA + 0x1A100
BUFFER, SPACE = DATA + 0x1B000, 0x8000
SIZE = 0x23000
CONTENT = {
    "content/a.bin": bytes(range(256)) * 9, "content/empty": b"", "content/Data/One.TXT": b"one", "content/Data/two.txt": b"two two",
    "content/Data/deep/x/y.bin": random.Random(1).randbytes(5000), "content/data2/z": b"z" * 64, "content/B.bin": b"\x80" * 33,
}
cases = []


class Files(Program):
    def __init__(self, clients=2):
        super().__init__(size=SIZE)
        self.names = {}
        self.text = TEXT
        for client in CLIENTS[:clients]:
            self.call("FSAddClient", client, 0)
        for block in BLOCKS:
            self.call("FSInitCmdBlock", block)

    def name(self, text):
        text = text.encode("latin-1") + b"\0"
        if text not in self.names:
            assert self.text + len(text) <= OUT
            self.put(self.text - DATA, text)
            self.names[text] = self.text
            self.text += len(text)
        return self.names[text]

    def out(self, words=1):
        for i in range(words):
            self.peek(OUT + 4 * i)
        return self.steps

    def open(self, function, *args):
        self.poke(OUT, 0)
        self.call(function, *args)
        return self.peek(OUT)


def done(name, p, stop="returned", limit=2_000_000, content=CONTENT):
    ranges = [(OUT, 0x400), (BUFFER, SPACE), (QUEUE, 0x1000)]
    cases.append((name, {"code/Test.rpx": p.image(*ranges), **content}, limit, stop))


NAMES = ["a.bin", "A.BIN", "empty", "data", "Data/one.txt", "Data/Two.txt/", "data/deep/x/y.bin", "data/deep/..", "./data//./deep", "B.bin/x",
         "..", "missing", "missing/x", "new", "new/file", "new/File", "new/sub", "new/sub/deep", "log.txt", "LOG.TXT", ".", "", "a\\b", "c:x", "n" * 60]
PRIVATE = ["new", "new", "new/file", "new/File", "log.txt", "LOG.TXT", "b", "new/sub", "."]
MODES = ["r", "rb", "r+", "w", "wb", "w+", "wb+", "a", "a+", "ab+", "rw", "", "x", "r+b"]
MOUNTS = ["", "", "/vol/content/", "/VOL/Content/", "/vol/save/80000001/", "/vol/save/common/", "/vol/save/common/../80000001/", "/vol/save/80000002/", "/vol/", "/",
          "/vol/temp/0000000100000001/", "/vol/temp/0000000100000002/", "/vol/aoc0005000c12345678/", "/vol/storage_mlc01/sys/title/0005001b/10056000/content/",
          "/vol/storage_mlc01/sys/title/0005001b/1005600/content/", "/vol/external01/"]


def mixed(seed):
    """A long random sequence over every kind of volume, with errors but no faults."""
    r = random.Random(seed)
    p = Files(3)
    events = [p.routine(tag=1), p.routine(lambda q: q.call("FSGetVolumeState", CLIENTS[0]), tag=2)]
    p.put(ROUTE - DATA, events[0], 0x1234, 0, events[1], 0x5678, 0, 0, 0x9ABC, QUEUE)
    p.call("OSInitMessageQueue", QUEUE, MESSAGES, 6)
    p.put(BUFFER - DATA, r.randbytes(0x1000))
    if seed % 5:
        p.call("SAVEInit"), p.call("SAVEInitSaveDir", 1), p.call("SAVEInitSaveDir", 0xFF)
    temps = [(1, 1)]
    if seed % 3:
        p.call("TEMPInit")
        for size in (0x1000, 0x400000):
            p.call("TEMPCreateAndInitTempDir", size, r.randrange(2), OUT + 8), p.peek(OUT + 8)
            temps.append((p.peek(OUT + 8), p.peek(OUT + 12)))
    handles = [(0, True), (99, False)]
    for slot in (1, 0xFF):
        p.call("SAVEMakeDir", CLIENTS[0], BLOCKS[0], slot, p.name("new"), -1)
        if seed % 4 == 0:
            continue  # An open file blocks a rollback.
        for name, how in [("new/file", "w+"), ("log.txt", "a+"), ("new/file", "r+")]:
            handles.append((p.open("SAVEOpenFile", CLIENTS[0], BLOCKS[0], slot, p.name(name), p.name(how), OUT, -1), False))
        handles.append((p.open("SAVEOpenDir", CLIENTS[0], BLOCKS[0], slot, p.name("."), OUT, -1), True))
    for name in ("a.bin", "data/deep/x/y.bin", "empty"):
        handles.append((p.open("FSOpenFile", CLIENTS[0], BLOCKS[0], p.name("/vol/content/" + name), p.name("r"), OUT, -1), False))
    handles.append((p.open("FSOpenDir", CLIENTS[0], BLOCKS[0], p.name("/vol/content/data"), OUT, -1), True))
    everything = -1

    odd = (.05, .3, .8)[seed % 3]

    def path():
        if r.random() > odd:
            return p.name(r.choice(["/vol/content/" + r.choice(NAMES[:9]), "/vol/save/80000001/" + r.choice(PRIVATE), "/vol/save/common/" + r.choice(PRIVATE)]))
        return p.name(r.choice(MOUNTS) + r.choice(NAMES))

    def private():
        return p.name(r.choice(NAMES if r.random() < odd else PRIVATE))

    def mode():
        return p.name(r.choice(MODES if r.random() < odd else ["r+", "a+", "w+", "r", "r", "r"]))

    def pick(directory):
        some = [h for h, d in handles if d == directory]
        return r.choice(some[-9:]) if some and r.random() > odd / 9 else r.choice(handles)[0]

    for _ in range(260):
        c, b = CLIENTS[0] if r.random() > odd / 2 else r.choice(CLIENTS), r.choice(BLOCKS)
        flags = r.choice([0, 0, everything, 2])
        slot = r.choice([1, 1, 0xFF, 0xFE, 2, 0x101])
        temp = r.choice(temps)
        op = r.randrange(40)
        if op < 3:
            handles.append((p.open("FSOpenFile", c, b, path(), mode(), OUT, flags), False))
        elif op < 7:
            handles.append((p.open("SAVEOpenFile", c, b, slot, private(), mode(), OUT, flags), False))
        elif op < 9:
            handles.append((p.open("TEMPOpenFile", c, b, *temp, private(), mode(), OUT, flags), False))
        elif op == 9:
            p.call(*r.choice([("FSOpenDir", c, b, path()), ("SAVEOpenDir", c, b, slot, private())]), OUT, flags)
            handles.append((p.peek(OUT), True))
        elif op == 10:
            handles.append((p.open("FSOpenDir", c, b, path(), OUT, flags), True))
        elif op < 15:
            p.call("FSReadFile", c, b, BUFFER + 64 * r.randrange(32), r.choice([1, 1, 4, 7, 32]), r.choice([0, 1, 16, 100, 700]), pick(False), 0, flags)
        elif op < 19:
            p.call("FSWriteFile", c, b, BUFFER + 64 * r.randrange(32), r.choice([1, 1, 4, 7, 32]), r.choice([0, 1, 16, 100, 700]), pick(False), 0, flags)
        elif op < 21:
            p.call(r.choice(["FSReadFileWithPos", "FSWriteFileWithPos"]), c, b, BUFFER + 0x1000, r.choice([1, 3, 32]), r.choice([1, 50]), r.choice([0, 1, 64, 5000]), pick(False),
                   r.choice([0, 0, 1, 2]))
        elif op == 21:
            p.call("FSAppendFile", c, b, r.choice([1, 16]), r.choice([0, 5, 300]), pick(False), flags)
        elif op == 22:
            p.call("FSSetPosFile", c, b, pick(False), r.choice([0, 1, 40, 5000]), flags)
        elif op == 23:
            p.call("FSGetPosFile", c, b, pick(False), OUT, flags), p.out()
        elif op < 26:
            p.call("FSReadDir", c, b, pick(True), OUT, flags), p.out(28)
        elif op == 26:
            p.call(r.choice(["FSRewindDir", "FSCloseDir"]), c, b, pick(True), flags)
        elif op == 27:
            p.call(r.choice(["FSCloseFile", "FSFlushFile"]), c, b, pick(False), flags)
        elif op == 28:
            p.call("FSGetStatFile", c, b, pick(False), OUT, flags), p.out(10)
        elif op == 29:
            p.call(*r.choice([("FSGetStat", c, b, path()), ("SAVEGetStat", c, b, slot, private())]), OUT, flags), p.out(10)
        elif op < 32:
            route = ROUTE + 12 * r.randrange(3)
            p.call("FSGetStatAsync", c, b, path(), OUT + 0x100 + 0x80 * r.randrange(4), r.choice([0, everything]), route)
        elif op == 32:
            p.call(*r.choice([("FSMakeDir", c, b, path()), ("SAVEMakeDir", c, b, slot, private())]), flags)
        elif op == 33:
            p.call(*r.choice([("FSRemove", c, b, path()), ("SAVERemove", c, b, slot, private())]), flags)
        elif op == 34:
            p.call("FSChangeDir", c, b, path(), flags), p.call("FSGetCwd", c, b, OUT, r.choice([0, 13, 0x280]), flags), p.out(16)
        elif op == 35:
            p.call(*r.choice([("FSGetFreeSpaceSize", c, b, path()), ("SAVEGetFreeSpaceSize", c, b, slot)]), OUT, flags), p.out(2)
        elif op == 36:
            p.call(*r.choice([("FSFlushQuota", c, b, path(), flags), ("SAVEFlushQuota", c, b, slot, flags), ("SAVERollbackQuota", c, b, slot, flags)]))
        elif op == 37:
            p.call(*r.choice([("FSGetLastError", c), ("FSGetLastErrorCodeForViewer", c), ("FSGetVolumeState", c), ("FSGetClientNum",), ("FSSetCmdPriority", b, r.choice([0, 7, 32, 33])),
                              ("FSInitCmdBlock", BLOCKS[5]), ("TEMPChangeOthersMode", c, b, *temp, private(), r.choice([0, 4, 5]), flags)]))
        elif op == 38:
            p.call("OSReceiveMessage", QUEUE, OUT + 0x20, 0), p.call("FSGetAsyncResult", OUT + 0x20) if r.random() < .5 else None
        else:
            p.call(*r.choice([("FSUnmount", c, b, path(), flags), ("FSGetMountSource", c, b, r.randrange(3), OUT, flags), ("OSSleepTicks", 0, 200), ("FSMount", c, b, OUT, OUT + 0x20, 0x20, flags)]))
        if r.random() < .15:
            p.call("FSGetLastError", c)
    p.call("OSSleepTicks", 0, 400), p.call("SAVEShutdown"), p.call("TEMPShutdown")
    p.call("FSDelClient", CLIENTS[0], 0), p.call("FSGetClientNum")
    done(f"mixed-{seed}", p, None, 4_000_000)


def quotas():
    p = Files()
    c, b = CLIENTS[0], BLOCKS[0]
    p.call("SAVEInit"), p.call("SAVEInitSaveDir", 0xFF)
    f = p.open("SAVEOpenFile", c, b, 0xFF, p.name("big"), p.name("w+"), OUT, -1)
    for size in (0xFF0000, 0xFFFF, 1, 1):
        p.call("FSAppendFile", c, b, 1, size, f, -1), p.call("SAVEGetFreeSpaceSize", c, b, 0xFF, OUT, -1), p.out(2)
    p.call("FSGetLastErrorCodeForViewer", c), p.call("FSCloseFile", c, b, f, -1)
    p.call("SAVERollbackQuota", c, b, 0xFF, -1), p.call("SAVEGetFreeSpaceSize", c, b, 0xFF, OUT, -1), p.out(2)
    p.call("TEMPInit")
    for size, kind in [(0, 0), (1, 2), (0x10000000, 0), (1, 0), (0x10000001, 1)] + [(16, 1)] * 17:
        p.call("TEMPCreateAndInitTempDir", size, kind, OUT), p.out(2)
    p.call("TEMPShutdownTempDir", 1, 1), p.call("TEMPShutdownTempDir", 1, 1), p.call("TEMPCreateAndInitTempDir", 16, 0, OUT), p.out(2)
    done("quotas", p)
    p = Files()
    opened = p.name("a.bin"), p.name("r")
    for i in range(260):
        p.open("FSOpenFile", c, b, *opened, OUT, -1)
    done("handles", p)
    p = Files()
    for i, (name, room) in enumerate([("a/b/../c", 0x280), ("..", 0x280), ("/a", 0x280), ("", 0x40), ("x\\y", 0x280), ("d:e", 0x280), ("a" * 600, 0x280), ("q", 10)]):
        for f in ("SAVEGetSharedDataTitlePath", "SAVEGetSharedSaveDataPath"):
            p.call(f, 0x00050000, 0x10101000 + i, p.name(name), OUT, room), p.out(20)
    done("shared-names", p)


def callbacks():
    """Results and state notices with masked interrupts, reused blocks, full queues and freed storage."""
    for seed in range(24):
        r = random.Random(1000 + seed)
        p = Files()
        good, bad = p.name("/vol/content/a.bin"), p.name("/vol/content/none")
        notify = p.routine(lambda q: q.call("FSGetLastError", CLIENTS[0]), tag=1)
        nested = p.routine(lambda q: q.call("FSGetStatAsync", CLIENTS[0], BLOCKS[5], bad, OUT + 0x200, -1, ROUTE + 24), tag=2)
        reading = p.routine(lambda q: q.call("FSReadFileWithPos", CLIENTS[1], BLOCKS[4], BUFFER, 1, 64, 32, 1, 0, -1), tag=3)
        p.put(ROUTE - DATA, notify, 1, 0, nested, 2, 0, reading, 3, 0, 0, 4, QUEUE)
        p.call("OSInitMessageQueue", QUEUE, MESSAGES, r.choice([1, 2, 4]))
        p.open("FSOpenFile", CLIENTS[1], BLOCKS[4], good, p.name("r"), OUT, -1)
        for c in CLIENTS[:2]:
            p.call("FSSetStateChangeNotification", c, ROUTE + r.choice([0, 0, 36]))
        for block in BLOCKS[:4]:
            p.call("FSSetCmdPriority", block, r.randrange(33))
        for _ in range(30):
            c, b, op = r.choice(CLIENTS[:2]), r.choice(BLOCKS[:4]), r.randrange(9)
            if op < 4:
                p.call("FSGetStatAsync", c, b, r.choice([good, bad]), OUT + 0x100 + 0x80 * r.randrange(2), -1, ROUTE + 12 * r.randrange(4))
            elif op == 4:
                p.call("FSMount", c, b, OUT, OUT + 0x20, 0x20, -1)
            elif op == 5:
                state = p.call("OSDisableInterrupts")
                p.call("FSGetStatAsync", c, b, good, OUT + 0x180, -1, ROUTE), p.call("FSGetStat", c, BLOCKS[4], good, OUT + 0x80, -1)
                p.call("FSMount", c, BLOCKS[4], OUT, OUT + 0x20, 0x20, -1)
                p.call("OSRestoreInterrupts", state)
            elif op == 6:
                p.call("OSReceiveMessage", QUEUE, OUT + 0x20, 0), p.call("FSGetVolumeState", c)
            elif op == 7:
                p.call("FSGetStat", c, b, good, OUT + 0x80, -1), p.call("OSSleepTicks", 0, r.randrange(300))
            else:
                p.call("FSSetStateChangeNotification", c, r.choice([0, ROUTE, ROUTE + 36]))
        p.call("OSSleepTicks", 0, 2000)
        done(f"callbacks-{seed}", p, None)


def faults():
    c, b = CLIENTS[0], BLOCKS[0]
    end = DATA + SIZE + 0x10000000
    for i, build in enumerate([
            lambda p: p.call("FSAddClient", c + 1, 0), lambda p: p.call("FSAddClient", c + 4, 0), lambda p: p.call("FSAddClient", c, 0), lambda p: p.call("FSInitCmdBlock", c),
            lambda p: p.call("FSInitCmdBlock", b + 4), lambda p: p.call("FSInitCmdBlock", end), lambda p: p.call("FSOpenFile", c, b, 0, p.name("r"), OUT, 0),
            lambda p: p.call("FSOpenFile", c, b, p.name("x"), p.name("r"), OUT + 1, 0), lambda p: p.call("FSGetStat", c, b, p.name("x"), end, 0),
            lambda p: p.call("FSGetStat", c, b, p.name("x" * 0x280), OUT, 0), lambda p: p.call("FSOpenFile", c, b, p.name("x"), p.name("r" * 17), OUT, 0),
            lambda p: p.call("FSReadDir", c, b, 1, end, 0), lambda p: p.call("FSGetStatAsync", c, b, p.name("a.bin"), OUT, 0, 0), lambda p: p.call("FSGetStatAsync", c, b, p.name("a.bin"), b + 64, 0, ROUTE),
            lambda p: p.call("FSSetStateChangeNotification", c, ROUTE + 12), lambda p: p.call("FSSetStateChangeNotification", c, ROUTE + 24), lambda p: p.call("FSGetAsyncResult", 2),
            lambda p: (p.call("FSShutdown"), p.call("FSOpenFile", c, b, p.name("x"), p.name("r"), OUT, 0)), lambda p: (p.call("FSShutdown"), p.call("FSInit"), p.call("FSAddClient", c, 0)),
            lambda p: p.call("FSReadFile", c, b, end, 1, 64, p.open("FSOpenFile", c, b, p.name("a.bin"), p.name("r"), OUT, 0), 0, 0),
            lambda p: p.call("FSReadFile", c, b, end, 1, 0, p.open("FSOpenFile", c, b, p.name("a.bin"), p.name("r"), OUT, 0), 0, 0),
            lambda p: p.call("FSReadFile", c, b, BUFFER, 0x10000, 0x10000, p.open("FSOpenFile", c, b, p.name("a.bin"), p.name("r"), OUT, 0), 0, 0),
            lambda p: p.call("FSReadFile", c, b, BUFFER, 0x4000, 0x4000, p.open("FSOpenFile", c, b, p.name("a.bin"), p.name("r"), OUT, 0), 0, 0),
            lambda p: p.call("FSGetFreeSpaceSize", c, b, p.name("."), OUT + 4, 0), lambda p: p.call("SAVEOpenFile", c, b, 1, p.name("x"), p.name("w"), OUT, 0),
            lambda p: (p.call("TEMPInit"), p.call("TEMPCreateAndInitTempDir", 64, 0, OUT + 4)), lambda p: p.call("FSMount", c, b, OUT, OUT, 0x281, 0),
            lambda p: p.call("FSMount", c, b, end, OUT, 0x20, 0), lambda p: p.call("FSGetMountSource", c, b, 0, end, 0)]):
        p = Files()
        p.put(ROUTE - DATA, 0, 0, 0, DATA, 0, 0, 0x02000000, 0, QUEUE)
        build(p)
        done(f"fault-{i}", p, None, 100_000)


def screens():
    for seed in range(12):
        r = random.Random(2000 + seed)
        p = Files()
        p.call("OSScreenInit")
        for screen in (0, 1):
            p.call("OSScreenGetBufferSizeEx", screen)
        heap = [p.call("MEMAllocFromDefaultHeapEx", 0x500000 if s else 0x1000000, 0x100) for s in (0, 1)]
        for screen in (0, 1):
            p.call("OSScreenSetBufferEx", screen, heap[screen]), p.call("OSScreenClearBufferEx", screen, r.getrandbits(32)), p.call("OSScreenEnableEx", screen, 1)
        for _ in range(40):
            screen, op = r.randrange(2), r.randrange(5)
            if op == 0:
                p.call("OSScreenFlipBuffersEx", screen)
            elif op == 1:
                p.call("OSScreenPutPixelEx", screen, r.choice([0, 5, 853, 854, 1279, 1280, -1]), r.choice([0, 7, 479, 480, 719, 720]), r.getrandbits(32))
            else:
                p.call("OSScreenPutFontEx", screen, r.randrange(-2, 110), r.randrange(-2, 32), p.name("".join(chr(r.randrange(32, 256)) for _ in range(r.randrange(1, 40)))))
        p.call("OSScreenFlipBuffersEx", 0), p.call("OSScreenFlipBuffersEx", 1), p.call("OSSleepTicks", 0, 3000000)
        done(f"screens-{seed}", p, None, 200_000_000)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--original", type=Path, required=True)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/wii-u")
    parser.add_argument("--only", default="")
    args = parser.parse_args()
    for seed in range(120):
        mixed(seed)
    quotas(), callbacks(), faults(), screens()
    cases = [c for c in cases if args.only in c[0]]
    sys.exit(0 if compare(args.exe.resolve(), args.original.resolve(), cases) else 1)
