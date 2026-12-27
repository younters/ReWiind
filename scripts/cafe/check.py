"""Generate small Café objects in memory. No game, SDK, firmware or keys."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import zlib

ROOT = Path(__file__).resolve().parents[2]
ENTRY = 0x02000000
BLR = 0x4E800020


def words(*values):
    return struct.pack(f">{len(values)}I", *values)


def module(code, *, compressed=False, library=False, imports=(), entry=ENTRY, preinit=None,
           tls=False, payload=b"", export=None):
    sections = []

    def add(kind, flags=0, base=0, data=b"", link=0, info=0, stride=0):
        sections.append((kind, flags, base, data, link, info, stride))
        return len(sections) - 1

    add(0)
    add(1, 6 | (0x08000000 if compressed else 0), ENTRY, words(*code))
    add(1 if payload else 8, 3, 0x10000000, payload.ljust(256, b"\0"))
    if preinit is not None:
        add(0x80000001, 6, 0xC0001000, words(1, 0, preinit, 16) + b"__preinit_user\0")
    if export is not None:
        name, address = export
        add(0x80000001, 6, 0xC0002000, words(1, 0, address, 16) + name.encode() + b"\0")
    if tls:
        data_slot = add(1, 0x04000003, 0x10000200, words(0, 57))
        strings = add(3, data=b"\0key\0")
        symbols = bytes(16) + words(1, 4, 4, 0x16000000 | data_slot)
        table = add(2, data=symbols, link=strings, info=1, stride=16)
        add(4, data=words(0x10000000, 256 | 68, 0, 0x10000004, 256 | 78, 0),
            link=table, info=2, stride=12)
    if imports:
        names, symbols, relas = b"\0", bytes(16), b""
        for index, (symbol, call) in enumerate(imports, start=1):
            provider = 0xC0000000 + index * 64
            owner, _, symbol = symbol.rpartition(":")
            data = symbol.startswith("MEM")
            slot = add(0x80000002, 2 if data else 6, provider, (words(1, 0) + (owner or "coreinit").encode()).ljust(64, b"\0"))
            symbols += words(len(names), provider + 24, 0, (0x11000000 if data else 0x12000000) | slot)
            names += symbol.encode() + b"\0"
            if data:
                # High-adjusted and low halfwords in a lis/lwz pair.
                relas += words(ENTRY + call * 4 + 2, index << 8 | 6, 0)
                relas += words(ENTRY + call * 4 + 6, index << 8 | 4, 0)
            else:
                relas += words(ENTRY + call * 4, index << 8 | 10, 0)
        strings = add(3, data=names)
        table = add(2, data=symbols, link=strings, info=1, stride=16)
        add(4, data=relas, link=table, info=1, stride=12)
    crc = add(0x80000003)
    info = bytearray(96)
    struct.pack_into(">I", info, 0, 0xCAFE0402)
    struct.pack_into(">I", info, 52, 0 if library else 2)
    add(0x80000004, data=info)
    image = bytearray(64 + len(sections) * 40)
    image[:9] = b"\x7fELF\x01\x02\x01\xca\xfe"
    image[16:52] = words(0xFE010014, 1, entry, 0, 64, 0, 52 << 16, 40, len(sections) << 16)
    for i, (kind, flags, base, data, link, target, stride) in enumerate(sections):
        if i == 0:
            continue
        if i == crc:
            data = words(*(0 if s[0] == 8 else zlib.crc32(s[3]) for s in sections))
        if flags & 0x08000000:
            data = words(len(data)) + zlib.compress(data)
        start = 64 + i * 40
        image[start:start + 40] = words(0, kind, flags, base, 0 if kind == 8 else len(image),
                                        len(data), link, target, 4, stride)
        if kind != 8:
            image.extend(data)
    return image


def archive(code, library=b"", padding=0):
    # Split the module across a raw block and one Zstandard frame made
    # of a raw literals block and a final RLE block of padding.
    first = bytes(65520) + code[:16]
    body = code[16:] + library
    second = (bytes.fromhex("28 b5 2f fd 60 00 ff") +
              (len(body) << 3).to_bytes(3, "little") + body +
              ((65536 - len(body)) << 3 | 3).to_bytes(3, "little") + b"\0")
    index = struct.pack(">QHH", 0, 65535, len(second) - 1).ljust(40, b"\0")
    names = b"\x130005000012345600_v0\x04code\x08Test.rpx"
    records = words(0x7FFFFFFF, 1, 1, 0, 0, 2, 1, 0, 20, 3, 2 if library else 1, 0,
                    0x80000019, 65520, len(code), 0)
    if library:
        records += words(0x80000000 | len(names), 65520 + len(code), len(library), 0)
        names += b"\x0bExample.rpl"
    data, footer = bytearray(padding), bytearray()
    for part in [first + second, index, names, records, b"", b""]:
        footer.extend(struct.pack(">QQ", len(data), len(part)))
        data.extend(part)
    footer.extend(bytes(32) + struct.pack(">QII", len(data) + 144, 0x61BF3A01, 0x169F52D6))
    data.extend(footer)
    data[-48:-16] = hashlib.sha256(data).digest()
    return data


missing = set()


def differ(name, actual, expected):
    # How the work was divided between translated and interpreted code is each build's own affair.
    own = {"translated", "fallback", "modules"}
    missing.update(k for k in expected if k not in own and k not in actual)
    names = [k for k in expected if k in actual and k not in own] + [k for k in actual if k not in expected and k not in own]
    wrong = {k: (actual.get(k), expected.get(k)) for k in names if actual.get(k) != expected.get(k)}
    assert not wrong, (name, wrong)


def check(exe, compare):
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "Test.rpx"
        report = Path(directory) / "report.json"

        def invoke(*args, ok=True):
            command = [exe, "wii-u"] if exe.name == "rewiind" else [exe]
            result = subprocess.run([*command, *args], capture_output=True, text=True, timeout=10)
            assert result.returncode == (0 if ok else 1), (args, result)
            return json.loads(result.stdout) if result.stdout else result.stderr

        def run(code, stop, cycles, status=None, fault=None, limit=100, **options):
            path.write_bytes(module(code, **options))
            args = ["run", path, "--max-cycles", str(limit)]
            actual = invoke(*args, ok=stop in ("returned", "exited"))
            assert isinstance(actual, dict), (args, actual)
            keys = ("stop", "cycles", "guest_status", "fault")
            got = {**actual, "fault": actual["fault"]["kind"] if actual.get("fault") else None}
            assert tuple(got.get(k) for k in keys) == (stop, cycles, status, fault), actual
            if compare:
                for name in ("original", "hybrid"):
                    report.unlink(missing_ok=True)
                    result = subprocess.run([ROOT / "target/cafe-reference" / name, *args,
                                             "--report", report], capture_output=True, text=True, timeout=10)
                    assert report.exists(), result
                    expected = json.loads(report.read_text())["wii_u"]["execution"]
                    differ(name, actual, expected)
            return actual

        path.write_bytes(module([BLR]))
        summary = invoke("inspect", path)
        assert summary["entry"] == "0x02000000" and summary["role"] == "rpx", summary
        run([0x3860002A, BLR], "returned", 2, 42, limit=2)
        run([0x7C0004AC, 0x7C2004AC, 0x7C001BAC, BLR], "returned", 4, 1, compressed=True)
        run([0x7C4004AC], "fault", 0, fault="invalid_instruction")
        run([0x4C000064], "fault", 0, fault="privileged")
        run([0x44000002], "fault", 0, fault="syscall")
        run([0x7FE00008], "fault", 0, fault="trap")
        run([0x48000000], "cycle_limit", 17, limit=17)
        run([BLR], "cycle_limit", 0, limit=0)
        run([0x80640000, 0x88630000, BLR], "returned", 3, ord("/"))
        run([0x3C801000, 0x3860FFFF, 0x90640000, 0x80640000, BLR], "returned", 5, -1)
        bad = run([0x3C800200, 0x90640000], "fault", 1, fault="memory")
        assert {k: bad["fault"][k] for k in ("address", "length", "access")} == {"address": "0x02000000", "length": 4, "access": "write"}
        run([0x48000000], "returned", 2, 3, imports=[("OSGetCoreCount", 0)])
        run([0x38600007, 0x48000001], "exited", 3, 7, imports=[("_Exit", 1)])
        run([0x7FE802A6, 0x48000001, 0x7FE803A6, BLR], "returned", 5, 1, imports=[("OSGetCoreId", 1)])
        run([0x60000000] * 20 + [0x48000000], "returned", 22, 1, imports=[("OSGetTick", 20)])
        run([0x48000000], "returned", 2, 0x01400100, imports=[("OSGetCurrentThread", 0)])
        run([0x38600010, 0x48000000], "fault", 3, fault="service_argument", imports=[("OSGetThreadSpecific", 1)])
        run([0x38600003, 0x38800017, 0x7FE802A6, 0x48000001, 0x7FE803A6, 0x48000000],
            "returned", 8, 23, imports=[("OSSetThreadSpecific", 3), ("OSGetThreadSpecific", 5)])
        run([0x3C601000, 0x7FE802A6, 0x48000001, 0x7FE803A6, 0x48000000],
            "returned", 7, 1, imports=[("OSInitMutex", 2), ("OSTryLockMutex", 4)])
        run([0x3C601000, 0x38800000, 0x7FE802A6, 0x48000001, 0x7FE803A6, 0x48000000],
            "fault", 8, fault="thread_wait", imports=[("OSInitSemaphore", 3), ("OSWaitSemaphore", 5)])
        run([0x38600010, 0x3D800000, 0x818C0000, 0x7D8903A6, 0x4E800420],
            "returned", 6, 0x40000000, imports=[("MEMAllocFromDefaultHeap", 1)])
        run([0x3860000D, 0x3880FFE0, 0x3D800000, 0x818C0000, 0x7D8903A6, 0x4E800420],
            "returned", 7, 0x4DFFFFE0, imports=[("MEMAllocFromDefaultHeapEx", 2)])
        run([0x38600010, 0x3D800000, 0x818C0000, 0x7D8903A6, 0x4E800420],
            "fault", 6, fault="service_argument", imports=[("MEMFreeToDefaultHeap", 1)])
        run([0x3860002A, BLR, 0x48000000], "returned", 4, 42,
            imports=[("CoreInitDefaultHeap", 2)], preinit=ENTRY + 8)
        run([0x3860002A, BLR, BLR], "fault", 1, fault="custom_heap", preinit=ENTRY + 8)
        run([0x3C601000, 0x7FE802A6, 0x48000001, 0x7FE803A6, 0x80630000, BLR],
            "returned", 7, 57, imports=[("__tls_get_addr", 2)], tls=True)
        run([0x3C601000, 0x38830020, 0x7FE802A6, 0x48000001, 0x7FE803A6, 0x80640000, BLR],
            "returned", 8, -2147483647, imports=[("OSDynLoad_Acquire", 3)], payload=b"coreinit.rpl\0")
        run([0x3C601000, 0x38830020, 0x48000000],
            "returned", 4, -6, imports=[("OSDynLoad_IsModuleLoaded", 2)], payload=b"absent.rpl\0")
        lib = path.with_name("Example.rpl")
        lib.write_bytes(module([0x38600000, BLR, 0x38600025, BLR], library=True,
                               export=("answer", ENTRY + 8)))
        run([0x48000000], "returned", 5, 37, imports=[("example:answer", 0)])
        lib.write_bytes(module([0x38600001, BLR, 0x38600025, BLR], library=True,
                               export=("answer", ENTRY + 8)))
        run([0x48000000], "fault", 2, fault="rpl_init", imports=[("example:answer", 0)])
        lib.write_bytes(module([0x48000000], library=True, entry=0,
                               imports=[("util:value", 0)], export=("answer", ENTRY)))
        util = path.with_name("Util.rpl")
        util.write_bytes(module([0x3860002A, BLR], library=True, entry=0, export=("value", ENTRY)))
        run([0x48000000], "returned", 4, 42, imports=[("Example.rpl:answer", 0)])
        assert invoke("inspect", path)["libraries"] == ["example", "util"]
        util.write_bytes(module([0x48000000], library=True, entry=0,
                                imports=[("example:answer", 0)], export=("value", ENTRY)))
        assert "cycle" in invoke("run", path, ok=False)
        lib.unlink()
        util.unlink()
        run([0x48000000], "fault", 2, fault="unresolved_import", imports=[("UnknownService", 0)])
        run([BLR, 0x48000000], "returned", 1, 1, imports=[("UnknownService", 1)])
        run([0x48000000, 0x48000000], "fault", 2, fault="unresolved_import",
            imports=[("ZZZ", 0), ("AAA", 1)])
        path.write_bytes(module([0x48000000], imports=[("exit", 0), ("exit", 0)]))
        assert "overlapping" in invoke("run", path, ok=False)
        data = module([BLR])
        data[-1] ^= 1
        path.write_bytes(data)
        assert "CRC" in invoke("inspect", path, ok=False)
        for length in [0, 9, 51, 52, 64, len(data) - 1]:
            path.write_bytes(data[:length])
            invoke("inspect", path, ok=False)
        path = path.with_suffix(".rpl")
        path.write_bytes(module([BLR], library=True))
        assert invoke("inspect", path)["role"] == "rpl"
        assert "importing RPX" in invoke("run", path, ok=False)
        path = path.with_suffix(".wua")
        data = archive(module([0x3860002A, BLR]))
        path.write_bytes(data)
        assert invoke("inspect", path, "--verify-archive")["program"] == "Test.rpx"
        assert invoke("run", path)["guest_status"] == 42
        if compare:
            for name in ("original", "hybrid"):
                subprocess.run([ROOT / "target/cafe-reference" / name, "run", path,
                                "--report", report], check=True, timeout=10)
                assert json.loads(report.read_text())["wii_u"]["execution"]["guest_status"] == 42
        data[0] ^= 1
        path.write_bytes(data)
        assert "SHA-256" in invoke("inspect", path, "--verify-archive", ok=False)
        assert invoke("run", path)["guest_status"] == 42
        data[-1] ^= 1
        path.write_bytes(data)
        assert "footer" in invoke("run", path, ok=False)
        # A second archive includes a referenced RPL and enough padding to
        # exercise the streaming digest across multiple input buffers.
        caller = module([0x48000000], imports=[("example:answer", 0)])
        callee = module([0x38600025, BLR], library=True, entry=0, export=("answer", ENTRY))
        path.write_bytes(archive(caller, callee, padding=1 << 20))
        assert invoke("inspect", path, "--verify-archive")["libraries"] == ["example"]
        assert invoke("run", path)["guest_status"] == 37
        if compare:
            for name in ("original", "hybrid"):
                subprocess.run([ROOT / "target/cafe-reference" / name, "run", path,
                                "--report", report], check=True, timeout=10)
                assert json.loads(report.read_text())["wii_u"]["execution"]["guest_status"] == 37
        collection = Path(directory) / "collection"
        for title, number in (("0005000012345600_v0", 1), ("0005000e12345600_v9", 2),
                              ("0005000E12345600_v16", 3), ("0005000e12345700_v80", 4)):
            folder = collection / title / "code"
            folder.mkdir(parents=True)
            (folder / "Test.rpx").write_bytes(module([0x38600000 | number, BLR]))
        assert invoke("run", collection)["guest_status"] == 3
        assert invoke("run", collection, "--update-version", "none")["guest_status"] == 1
        assert invoke("run", collection, "--update-version", "9", "--rpx", "test.RPX")["guest_status"] == 2
        assert "missing" in invoke("run", collection, "--update-version", "1", ok=False)
        folder = collection / "0005000012345700_v0" / "code"
        folder.mkdir(parents=True)
        assert "multiple" in invoke("run", collection, ok=False)
        assert invoke("run", collection, "--title-id", "0005000012345600")["guest_status"] == 3
        direct = Path(directory) / "extracted"
        folder = direct / "code"
        folder.mkdir(parents=True)
        (folder / "Another.rpx").write_bytes(module([0x3860002A, BLR]))
        (folder / "Test.rpx").write_bytes(module([BLR]))
        app = folder / "app.xml"
        app.write_text("<app><title_id>0005000012345600</title_id><title_version>0010</title_version></app>")
        cos = folder / "cos.xml"
        cos.write_text('<app><argstr>/vol/code/Test.rpx "two words" "" final</argstr></app>')
        assert invoke("inspect", direct)["title_id"] == "0005000012345600"
        assert invoke("run", direct)["guest_status"] == 4
        if compare:
            for name in ("original", "hybrid"):
                subprocess.run([ROOT / "target/cafe-reference" / name, "run", direct,
                                "--report", report], check=True, timeout=10)
                assert json.loads(report.read_text())["wii_u"]["execution"]["guest_status"] == 4
        cos.write_text("<app><argstr>../Test.rpx</argstr></app>")
        assert "no matching" in invoke("run", direct, ok=False)
        cos.write_text("<app><argstr/><argstr/></app>")
        assert "duplicate" in invoke("run", direct, ok=False)
        assert invoke("run", direct, "--rpx", "Another.rpx")["guest_status"] == 42
        patch = collection / "0005000E12345600_v16" / "code"
        (patch / "app.xml").write_text(app.read_text())
        assert "disagrees" in invoke("inspect", collection, "--title-id", "0005000012345600", ok=False)
        (patch / "app.xml").write_text(app.read_text().replace("00050000", "0005000e"))
        (patch / "cos.xml").write_text("<app><argstr>Test.rpx</argstr></app>")
        assert invoke("run", collection, "--title-id", "0005000012345600")["guest_status"] == 3
        (patch / "Test.rpx").write_bytes(caller)
        base = collection / "0005000012345600_v0" / "code"
        (base / "Example.rpl").write_bytes(callee)
        assert invoke("run", collection, "--title-id", "0005000012345600")["guest_status"] == 37
        (patch / "Example.rpl").write_bytes(module([0x38600019, BLR], library=True, entry=0,
                                                   export=("answer", ENTRY)))
        assert invoke("run", collection, "--title-id", "0005000012345600")["guest_status"] == 25
    if missing:
        print("Report sections still to port:", ", ".join(sorted(missing)))
    print("Café module and execution checks passed" + (" against both reference builds" if compare else ""))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--compare", action="store_true")
    parser.add_argument("--exe", type=Path, default=ROOT / "target/wii-u")
    args = parser.parse_args()
    check(args.exe.resolve(), args.compare)
