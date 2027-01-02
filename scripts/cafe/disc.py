"""Run a title from made-up discs, with keys made for the test, and from its folder: both runs must give the same report."""
import argparse
import hashlib
import json
from pathlib import Path
import random
import struct
import subprocess
import sys
import tempfile

from check import ROOT
from files import BLOCKS, BUFFER, CLIENTS, OUT, Files

SECTOR, BLOCK, HASHED = 0x8000, 0x10000, 0xFC00
ID, SYSTEM = 0x0005000012345600, 0x0005001012345600
R = random.Random(7)
DISC, SHARED, TITLE = R.randbytes(16), R.randbytes(16), R.randbytes(16)
LARGE = R.randbytes(300_000)
META = f"<app><title_id>{ID:016x}</title_id><title_version>0003</title_version></app>".encode()


def encrypt(key, iv, data):
    data += bytes(-len(data) % 16)
    return subprocess.run(["openssl", "enc", "-aes-128-cbc", "-nopad", "-K", key.hex(), "-iv", iv.hex()], input=data, capture_output=True, check=True).stdout


def vector(offset):
    return struct.pack(">QQ", 0, offset >> 16)


def pad(data, size=SECTOR):
    return data + bytes(-len(data) % size)


def listing(files, clusters):
    """The table of files. `files` maps paths to (cluster, offset, size); clusters are (sector, sectors)."""
    entries, names = [(1 << 24, 0, None, 0)], bytearray(b"\0")

    def add(tree, parent):
        for name, value in tree.items():
            at = len(names)
            names.extend(name.encode() + b"\0")
            if isinstance(value, dict):
                own = len(entries)
                entries.append(None)
                add(value, own)
                entries[own] = (1 << 24 | at, parent, len(entries), 0)
            else:
                cluster, offset, size = value
                assert offset % 32 == 0
                entries.append((at, offset // 32, size, cluster))

    tree = {}
    for path, value in files.items():
        *folders, name = path.split("/")
        place = tree
        for folder in folders:
            place = place.setdefault(folder, {})
        place[name] = value
    add(tree, 0)
    entries[0] = (1 << 24, 0, len(entries), 0)
    out = struct.pack(">4sII20x", b"FST\0", 32, len(clusters))
    for start, size in clusters:
        out += struct.pack(">II24x", start, size)
    return out + b"".join(struct.pack(">IIIHH", a, b, c, 0x440, d) for a, b, c, d in entries) + names


def partition(key, files, clusters):
    """`clusters` are the encrypted contents after the table of files."""
    places, at = [(0, 0)], 2
    for data in clusters:
        places.append((at, len(data) // SECTOR))
        at += len(data) // SECTOR
    table = listing(files, places)
    assert len(table) <= SECTOR
    head = pad(struct.pack(">IIIIIII", 0xCC93A4F5, SECTOR, 0, 0, 0, len(table), 1))
    return head + pad(encrypt(key, bytes(16), table)) + b"".join(clusters)


def sheets(key, files):
    """The files of one ticket: each starts on 64 KiB and has a vector of its own."""
    out, places = b"", {}
    for path, data in files.items():
        out = pad(out, BLOCK)
        places[path] = (len(out), len(data))
        out += encrypt(key, vector(len(out)), data)
    return pad(out), places


def plain(key, files, index):
    """A content without hashes is one chain."""
    data, places = b"", {}
    for path, part in files.items():
        data = pad(data, 32)
        places[path] = (len(data), len(part))
        data += part
    return encrypt(key, struct.pack(">H14x", index), pad(data)), places


def hashed(key, files):
    data, places = b"", {}
    for path, part in files.items():
        data = pad(data, 32)
        places[path] = (len(data), len(part))
        data += part
    data = pad(data, HASHED)
    blocks = [data[i:i + HASHED] for i in range(0, len(data), HASHED)]
    sums = [hashlib.sha1(b).digest() for b in blocks]
    out = b""
    for i, block in enumerate(blocks):
        group = (sums[i // 16 * 16:i // 16 * 16 + 16] + [bytes(20)] * 16)[:16]
        table = pad(b"".join(group), 0x400)
        out += encrypt(key, bytes(16), table) + encrypt(key, group[i % 16][:16], block)
    return out, places


def papers(title, version, key, kinds):
    ticket = bytearray(0x350)
    ticket[0x1BF:0x1CF] = encrypt(SHARED, struct.pack(">Q8x", title), key)
    ticket[0x1DC:0x1E4] = struct.pack(">Q", title)
    record = bytearray(0xB04) + b"".join(struct.pack(">IHHQ32x", i, i, kind, 0) for i, kind in enumerate(kinds))
    record[0x18C:0x194] = struct.pack(">Q", title)
    record[0x1DC:0x1E0] = struct.pack(">HH", version, len(kinds))
    return {"title.cert": b"none", "title.tik": bytes(ticket), "title.tmd": bytes(record)}


def disc(title):
    small = {k: v for k, v in title.items() if k != "content/hashed.bin"}
    one, places = plain(TITLE, small, 1)
    two, more = hashed(TITLE, {"content/before": b"x" * 40_000, "content/hashed.bin": title["content/hashed.bin"]})
    files = {**{k: (1, *v) for k, v in places.items()}, **{k: (2, *v) for k, v in more.items() if k != "content/before"}}
    game = partition(TITLE, files, [one, two])
    contents, inner = [], {}
    for i, sheet in enumerate([papers(SYSTEM, 0, R.randbytes(16), [0x2001]), papers(ID, 3, TITLE, [0x2001, 0x2001, 0x2003])]):
        data, places = sheets(DISC, sheet)
        contents.append(data)
        inner |= {f"{i + 2:02}/{k}": (i + 1, *v) for k, v in places.items()}
    tickets = partition(DISC, inner, contents)
    parts = [(b"SI", tickets), (b"GM%016X" % SYSTEM, bytes(SECTOR)), (b"GM%016X" % ID, game)]
    image, table = bytes(0x20000), struct.pack(">II20xI", 0xCCA6E67B, SECTOR, len(parts)).ljust(0x800, b"\0")
    for name, data in parts:
        table += struct.pack(">32sI92x", name, len(image) // SECTOR)
        image += pad(data)
    return b"WUP-P-TEST".ljust(0x18000, b"\0") + encrypt(DISC, bytes(16), table.ljust(SECTOR, b"\0")) + image[0x20000:]


def shrunk(image):
    """The same image with each sector stored once."""
    places, sectors, table = {}, [], []
    for i in range(0, len(image), SECTOR):
        sector = image[i:i + SECTOR]
        if sector not in places:
            places[sector] = len(sectors)
            sectors.append(sector)
        table.append(places[sector])
    head = struct.pack("<4sIIIQQ", b"WUX0", 0x1099D02E, SECTOR, 0, len(image), 0) + struct.pack(f"<{len(table)}I", *table)
    return pad(head) + b"".join(sectors)


def program():
    p = Files(1)
    client, block = CLIENTS[0], BLOCKS[0]
    for name, spots in [("small.txt", [0]), ("plain.bin", [0, 65_000, 131_000, 290_000]), ("hashed.bin", [0, 24_000, 64_000, 200_000, 290_000])]:
        handle = p.open("FSOpenFile", client, block, p.name(name), p.name("r"), OUT, 0)
        for spot in spots:
            p.call("FSSetPosFile", client, block, handle, spot, 0)
            p.call("FSReadFile", client, block, BUFFER, 1, 0x2000, handle, 0, 0)
            for i in range(0, 0x2000, 0x100):
                p.peek(BUFFER + i)
    return p.image((BUFFER, 0x2000))


def run(exe, path, *extra):
    result = subprocess.run([exe, *(["wii-u"] if exe.name == "rewiind" else []), "run", path, "--application", "--max-cycles", "3000000", *extra], capture_output=True, text=True, timeout=60)
    return json.loads(result.stdout) if result.stdout else result.stderr


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/wii-u")
    exe = parser.parse_args().exe.resolve()
    title = {"code/Test.rpx": program(), "code/app.xml": META, "code/cos.xml": b"<app><argstr>Test.rpx</argstr></app>",
             "content/small.txt": b"small", "content/plain.bin": LARGE, "content/hashed.bin": LARGE[::-1]}
    checks = []
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as folder:
        folder = Path(folder)
        for name, data in title.items():
            (folder / "title" / name).parent.mkdir(parents=True, exist_ok=True)
            (folder / "title" / name).write_bytes(data)
        expected = run(exe, folder / "title")
        checks.append(("the folder runs", isinstance(expected, dict) and expected["stop"] == "returned"))
        image = disc(title)
        plain_image, small_image = folder / "disc.wud", folder / "disc.wux"
        plain_image.write_bytes(image), small_image.write_bytes(shrunk(image))
        checks.append(("without a key", "put its key beside it" in str(run(exe, small_image))))
        (folder / "disc.key").write_text(R.randbytes(16).hex())
        checks.append(("with another disc's key", "is not its key" in str(run(exe, small_image))))
        (folder / "disc.key").write_text(DISC.hex())
        checks.append(("without the shared key", "all Wii U consoles share" in str(run(exe, small_image))))
        (folder / "common.key").write_bytes(R.randbytes(16))
        checks.append(("with a wrong shared key", "does not open this disc" in str(run(exe, small_image))))
        (folder / "common.key").write_text(SHARED.hex().upper() + "\n")
        for path in (plain_image, small_image):
            actual = run(exe, path)
            checks.append((path.suffix, actual == expected))
            if actual != expected:
                print(actual if isinstance(actual, str) else [(k, expected.get(k), v) for k, v in actual.items() if v != expected.get(k)])
        (folder / "common.key").unlink()
        memory = bytearray(R.randbytes(0x400))
        memory[0x90:0xA0] = SHARED
        (folder / "otp.bin").write_bytes(memory)
        checks.append(("a console's keys", run(exe, small_image) == expected))
        # One wrong byte in the hashed content.
        damaged = bytearray(image)
        damaged[-0x4000] ^= 1
        plain_image.write_bytes(damaged)
        checks.append(("damage is seen", run(exe, plain_image) != expected))
    for name, good in checks:
        if not good:
            print("FAIL", name)
    print(f"{sum(good for _, good in checks)} of {len(checks)} disc checks pass")
    sys.exit(0 if all(good for _, good in checks) else 1)
