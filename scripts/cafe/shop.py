"""Compare add-on content and the offline shop with the reference build."""
import argparse
from pathlib import Path
import random
import struct
import sys

from check import ROOT
from program import DATA, SLOTS, Program, compare

ID = 0x0005000C12345600
WORK, COUNT, TITLES, PATH, OUT, TEXT = DATA + 0x4000, DATA + 0x800, DATA + 0x900, DATA + 0xB00, DATA + 0xC00, DATA + 0x1000
SPOTS = [DATA + 0x2000 + 0x80 * i for i in range(6)]
FULL, ITEM, AOC = 0x015D0010, 0x015D0040, 0x015D0050
HOOKS = 0x01400000
META = b"<app><title_id>0005000c12345600</title_id><title_version>0030</title_version><group_id>1234aBcD</group_id></app>"
FILES = {"content/0010/Sub/F": b"abcde", "content/000a/G": b"fg", "content/00FF/empty": b"", "content/zzzz/no": b"1", "content/extra": b"h"}
ADDONS = {
    "good": {**FILES, "code/app.xml": META}, "bare": FILES, "none": None, "empty": {"content/readme": b""}, "code": {"code/app.xml": META},
    "wrong": {**FILES, "code/app.xml": META.replace(b"0030", b"0031")}, "broken": {**FILES, "code/app.xml": b"<app>"}, "many": {f"content/{i:04x}/a": b"x" for i in range(300)},
}
EC = sorted({name for name in SLOTS if name.startswith("nn_ec:")})
cases = []


def ec(name):
    found = [n for n in EC if n.startswith(f"nn_ec:{name}__")]
    assert found, name
    return SLOTS[found[0]]


def record(version=48, group=0x1234ABCD, title=ID):
    return struct.pack(">QIH", title, group, version) + f"/vol/aoc{title:016x}".encode().ljust(0x5A, b"\0")


def done(name, p, addon="good", stop=None, limit=2_000_000):
    base = {"0005000012345600_v0/code/Test.rpx": p.image((DATA + 0x800, 0x800), (DATA + 0x2000, 0x300), (WORK, 0x200))}
    if ADDONS[addon] is not None:
        base |= {f"0005000c12345600_v48/{k}": v for k, v in ADDONS[addon].items()}
    cases.append((name, base, limit, stop))


def program():
    p = Program()
    p.put(TITLES + 0x68 * 2 - DATA, record())
    return p


def sessions():
    for addon in ADDONS:
        for shop_first in (False, True):
            p = program()
            if shop_first:
                p.call(ec("Initialize"), 1), p.call("__ct__Q3_2nn2ec15ShoppingCatalogFv", SPOTS[0]), p.call(ec("RetrieveAocs"), SPOTS[0], 0, 0, 10)
            listing = COUNT, TITLES, 2, WORK, 322
            p.call("AOC_ListTitle", *listing), p.call("AOC_Initialize"), p.call("AOC_Initialize"), p.call("AOC_ListTitle", *listing), p.peek(COUNT)
            for at in (TITLES, TITLES + 0xD0):
                p.call("AOC_OpenTitle", PATH, at, WORK, 128)
            p.call("AOC_Finalize")
            p.call("FSAddClient", DATA + 0x10000, 0), p.call("FSInitCmdBlock", DATA + 0x12000)
            text = [p.put(at - DATA, value) and at for at, value in [(TEXT, b"/vol/aoc0005000c12345600/0010/sub/f\0"), (TEXT + 64, b"/vol/aoc0005000c12345600\0"), (TEXT + 128, b"r\0")]]
            p.call("FSOpenFile", DATA + 0x10000, DATA + 0x12000, text[0], text[2], OUT, -1), p.call("FSReadFile", DATA + 0x10000, DATA + 0x12000, OUT + 64, 1, 5, p.peek(OUT), 0, -1)
            p.call("FSChangeDir", DATA + 0x10000, DATA + 0x12000, text[1], -1)
            for at in (TITLES, TITLES + 0xD0, TITLES + 0xD0):
                p.call("AOC_CloseTitle", at)
            p.call("FSGetCwd", DATA + 0x10000, DATA + 0x12000, OUT, 0x80, -1), p.call("FSGetStatFile", DATA + 0x10000, DATA + 0x12000, 1, OUT + 0x80, -1)
            p.call("AOC_Finalize"), p.call("AOC_Finalize")
            done(f"session-{addon}-{int(shop_first)}", p, addon)


def purchases():
    p = program()
    high, low = ID >> 32, ID & 0xFFFFFFFF
    p.call("AOC_Initialize")
    for n in (0, 1, 2, 255, 256, 257, 8192, -1):
        p.call("AOC_CalculateWorkBufferSize", n)
    for n, hi, size, work in [(0, high, 128, WORK), (3, high, 128, WORK), (3, high, 127, WORK), (3, 0x50000, 128, WORK), (65537, high, 128, WORK), (3, high, 128, 0), (3, high, 128, WORK + 4),
                              (3, high, 128, COUNT)]:
        p.call("AOC_GetPurchaseInfo", COUNT, 0, hi, low, PATH, n, work, size)
    for args in [(COUNT, TITLES, 2, WORK, 321), (COUNT, TITLES, 2, 0, 322), (COUNT, TITLES, 2, TITLES + 192, 322), (COUNT, 0, 8193, 0, -1), (COUNT, WORK + 1, 0, WORK, -1)]:
        p.call("AOC_ListTitle", *args), p.peek(COUNT)
    for i, byte in enumerate((7, 8, 13, 14, 38, 101, 103)):
        changed = bytearray(record())
        changed[byte] ^= 1
        p.put(0x3000 + 0x68 * i, bytes(changed))
        p.call("AOC_OpenTitle", PATH, DATA + 0x3000 + 0x68 * i, WORK, 128), p.call("AOC_CloseTitle", DATA + 0x3000 + 0x68 * i)
    done("purchases", p)


def objects(seed):
    r = random.Random(seed)
    p = program()
    p.put(TEXT - DATA, b"USD\0", b"12345.67\0" + b"\0" * 7, b"x" * 60 + b"\0" * 4)
    hooks = [p.routine(result=DATA + 0x5000, tag=1), p.routine(tag=2), p.routine(result=0, tag=3)]
    if seed % 4 == 3:
        p.poke(HOOKS, r.choice(hooks[::2])), p.poke(HOOKS + 8, hooks[1])
    if seed % 5:
        p.call(ec("Initialize"), 1)
    queries, pages = [], []
    result = OUT + 0x20
    for i, value in enumerate([0, 0xC1603280, 0xA1606480, 0x80000000, 0xC0000000, -1]):
        p.put(result + 4 * i - DATA, value)
    for _ in range(70):
        op = r.randrange(20)
        spot = r.choice(SPOTS)
        if op < 2:
            at = p.call("__ct__Q3_2nn2ec5QueryFv", r.choice([spot, spot, 0]))
            queries.append(at)
            pages = [x for x in pages if x is not spot]
        elif op < 4:
            pages.append(p.call("__ct__Q3_2nn2ec15ShoppingCatalogFv", r.choice([spot, spot, 0])))
        elif op < 6:
            p.call("__ct__Q3_2nn2ec5MoneyFPCcN21", r.choice([0, SPOTS[0] + 0x400]), *[r.choice([0, TEXT, TEXT + 4]) if i != 1 else r.choice([0, TEXT]) for i in range(3)])
        elif op == 6 and queries:
            p.call(ec("SetSalesStatusFilter"), r.choice(queries), r.randrange(2))
        elif op == 7 and queries:
            p.call("__dt__Q3_2nn2ec5QueryFv", queries.pop(r.randrange(len(queries))), r.choice([0, 1, 0x40]) if seed % 4 == 3 else 0)
        elif op < 12 and pages:
            page = r.choice(pages)
            p.call(ec("RetrieveAocs"), page, r.choice([0, *queries]), r.choice([0, 0, 0, 1]), r.choice([10, 256, 0, 257]))
            for name in ("GetTotal", "GetNumItems"):
                p.call(ec(name), page)
            p.call(ec("GetItem"), page, r.randrange(2))
        elif op == 12:
            p.call(ec("GetErrorCode"), result + 4 * r.randrange(6))
        elif op == 13:
            p.call(ec(r.choice(["Login", "SynchronizeAocRights", "IsExecuting", "GetReturnCode", "Finish", "Initialize"])))
        elif op == 14:
            p.call(ec("GetBalance"), SPOTS[0]), p.call(ec("GetLastServerErrorMessage"), r.choice([0, OUT]), r.choice([0, OUT + 2]))
        elif op < 18:
            at = r.choice([SPOTS[1], ITEM]) if seed % 3 == 0 else SPOTS[1]
            for name in ("CheckDownloadable", "CheckPurchasable", "Download", "GetAoc", "GetSalesStatus", "GetSalesPrice", "GetPrice", "GetName", "GetDescription"):
                p.call(ec(name), at)
            p.call(ec("Purchase"), at, r.choice([0, SPOTS[2]])), p.call(ec("GetAttribute"), at, TEXT)
        else:
            at = r.choice([SPOTS[3], AOC]) if seed % 3 == 0 else SPOTS[3]
            for name in ("GetContentIndexes", "GetNumContents", "GetDataSize", "IsInstalled"):
                p.call(ec(name), at)
            p.second()
    done(f"objects-{seed}", p, r.choice(["good", "good", "many", "bare", "none", "broken"]))


def faults():
    end = 0x4E000000
    for i, call in enumerate([
            ("AOC_ListTitle", 0, 0, 1, end, 225), ("AOC_ListTitle", COUNT, TITLES + 4, 1, end, 225), ("AOC_ListTitle", COUNT, TITLES, 2, end, 322), ("AOC_ListTitle", TITLES + 100, TITLES, 2, WORK, 322),
            ("AOC_ListTitle", COUNT, end - 104, 2, WORK, 322), ("AOC_OpenTitle", end - 87, 0, end, 128), ("AOC_CloseTitle", TITLES + 4), ("AOC_OpenTitle", PATH, end - 96, WORK, 128),
            ("AOC_GetPurchaseInfo", end - 8, 0, 0, 0, PATH, 3, WORK, 128), ("AOC_GetPurchaseInfo", COUNT, 0, 0, 0, PATH + 1, 3, WORK, 128), ("AOC_GetPurchaseInfo", COUNT, 0, 0, 0, PATH, 3, end - 64, 128),
            (ec("GetTotal"), SPOTS[0]), (ec("GetTotal"), SPOTS[0] + 2), ("__dt__Q3_2nn2ec5QueryFv", SPOTS[0], 0x40), ("__ct__Q3_2nn2ec5MoneyFPCcN21", end, 0, 0, 0), ("__ct__Q3_2nn2ec5MoneyFPCcN21", 0, TEXT, 0, 0),
            (ec("GetAmount"), TEXT), (ec("GetLastServerErrorMessage"), OUT, OUT), (ec("GetLastServerErrorMessage"), OUT + 1, 0), (ec("GetAttribute"), SPOTS[0], end), (ec("RetrieveAocs"), SPOTS[0] + 2, 0, 0, 1),
            (ec("RetrieveAocs"), TEXT, 2, 0, 1), (ec("GetErrorCode"), 1), (ec("Purchase"), SPOTS[0], 2), (ec("SetSalesStatusFilter"), ITEM, 0), (ec("IsInstalled"), ITEM)]):
        p = program()
        p.put(TEXT - DATA, b"y" * 70)
        p.call(ec("Initialize"), 1), p.call(*call)
        done(f"fault-{i}", p)
    for i, (hook, flags) in enumerate([(DATA, 0), (0, 0x40), (DATA, 0x40)]):
        p = program()
        p.call("__ct__Q3_2nn2ec5QueryFv", SPOTS[0]), p.poke(HOOKS + (8 if flags else 0), hook)
        p.call("__dt__Q3_2nn2ec5QueryFv", SPOTS[0], flags) if flags else p.call("__ct__Q3_2nn2ec5QueryFv", 0)
        done(f"hook-{i}", p)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--original", type=Path, required=True)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/wii-u")
    parser.add_argument("--only", default="")
    args = parser.parse_args()
    sessions(), purchases(), faults()
    for seed in range(60):
        objects(seed)
    cases = [c for c in cases if args.only in c[0]]
    sys.exit(0 if compare(args.exe.resolve(), args.original.resolve(), cases) else 1)
