"""Compare accounts, the error dialog and the keyboard with a reference runner."""
import argparse
from concurrent.futures import ProcessPoolExecutor
import functools
from pathlib import Path
import random
import re
import struct
import sys
import tempfile
import zlib

from check import ROOT
from program import DATA, LOG, SLOTS, Program, compare, execute

SIZE = 0x50000
FREE = DATA + 0x10000
HOLE = 0x0F000000
SECOND = 62_156_250
USER = 0x80000001
# Functions from here on are not in the first reference.
SINCE = 0x01022100
cases = []


def symbols(*modules):
    return [k for k in SLOTS if k.partition(":")[0] in modules and ":" in k]


@functools.cache
def named(module, start):
    """The full name of the export that is, or alone begins with, `start`."""
    if f"{module}:{start}" in SLOTS:
        return f"{module}:{start}"
    found = [k for k in symbols(module) if k.startswith(f"{module}:{start}__")] or [k for k in symbols(module) if k.startswith(f"{module}:{start}")]
    if len(found) > 1:
        # A later function may share the short name. The programs mean the first one.
        found = [k for k in found if SLOTS[k] < SINCE]
    assert len(found) == 1, (module, start, found)
    return found[0]


def service(module):
    return lambda p, start, *args: p.call(named(module, start), *args)


def done(name, program, *ranges, limit=3_000_000, stop="returned"):
    cases.append((name, program.image(*ranges), limit, stop))


def fault(name, prepare, module, start, *args, stop="service_argument"):
    p = Program(size=SIZE)
    prepare(p)
    p.call(named(module, start), *args)
    cases.append((name, p.image(), 300_000, stop))


def signature(symbol):
    """Kinds of the integer arguments behind a decorated name: a pointer's class, "" for data, "()" for code, or None for a number."""
    head, _, rest = symbol.partition("__") if not symbol.startswith("__") else (lambda m: (m[1], "", m[2]))(re.match(r"(__[a-zA-Z]+)__(.*)", symbol))
    kinds, i = [], 0

    def path():
        nonlocal i
        count = 1
        if rest[i] == "Q":
            count, i = int(rest[i + 1]), i + 3
        for _ in range(count):
            size = re.match(r"\d+", rest[i:])[0]
            i += len(size)
            name = rest[i:i + int(size)]
            i += int(size)
        return name

    owner = path() if rest[:1] == "Q" or rest[:1].isdigit() else None
    member = "__ct" in head or "__dt" in head or owner and (owner[0].isupper() or owner == "Cafe")
    if member and owner != "Cafe" and owner != "Rpl":
        kinds.append(owner)
    while rest[i] in "CS":
        i += 1
    assert rest[i] == "F", symbol
    i += 1
    seen = []
    while i < len(rest):
        if rest[i] in "TN":
            count, i = (int(rest[i + 1]), i + 1) if rest[i] == "N" else (1, i)
            seen += [seen[int(rest[i + 1]) - 1]] * count
            i += 2
            continue
        pointer, wide = False, False
        while rest[i] in "PRCUA":
            if rest[i] == "A":
                i = rest.index("_", i)
            pointer |= rest[i] in "PR"
            i += 1
        if rest[i] == "F":
            depth = 1
            while depth:
                i += 1
                depth += (rest[i] == "F") - (rest[i] == "_" and not rest[i - 1].isdigit() or rest[i:i + 2] == "_v")
            i += 2
            seen.append("()")
        elif rest[i] in "Q" or rest[i].isdigit():
            name = path()
            seen.append(name if pointer or name in ("Result", "TitleID", "TaskResult") else None)
        else:
            seen.append("" if pointer else "wide" if rest[i] in "LxW" else None if rest[i] != "v" else "void")
            i += 1
    for kind in seen:
        if kind == "wide":
            kinds += [None] * (1 + len(kinds) % 2) + [None]
        elif kind != "void":
            kinds.append(kind)
    return kinds


def sweep(name, names, places, numbers, seed, steps, prepare, routines=(0,), bad=0.004, ranges=()):
    """Random calls whose pointers mostly suit their classes. A fault ends the program, and must be the same one."""
    r = random.Random(f"{name}-{seed}")
    p = Program(size=SIZE)
    for i in range(0x4000, 0x7000, 4):
        p.put(i, r.choice([0, 0, 0, 1, 2, 0x20, 0x61620000, 0xFFFFFFFE, r.getrandbits(32)]))
    prepare(p)
    scratch = [DATA + n for n in range(0x4000, 0x6000, 0x140)]
    for _ in range(steps):
        symbol = r.choice(names)
        args = []
        for kind in signature(symbol.partition(":")[2]) if "__" in symbol else [r.choice(["", None]) for _ in range(5)]:
            if r.random() < bad:
                args.append(r.choice([1, 3, HOLE, DATA + 1, DATA + SIZE - 4, 0x01400000]))
            elif kind is None:
                args.append(r.choice(numbers))
            elif kind == "()":
                args.append(r.choice(routines))
            else:
                args.append(r.choice(places.get(kind, scratch)))
        p.call(symbol, *args)
        if r.random() < .2:
            p.second()
        if r.random() < .1:
            sleep(p, r.choice([1, 5, SECOND]))
    cases.append((f"{name}-{seed}", p.image((DATA, 0x7000), *ranges), 10**11, None))


def sleep(p, ticks):
    p.call("OSSleepTicks", ticks >> 32, ticks)


act, acp, boss, fp, nfp, olv = map(service, ("nn_act", "nn_acp", "nn_boss", "nn_fp", "nn_nfp", "nn_olv"))
TASK, OTHER, TITLE, SETTING, REPORT, WORK, COUNT, TEXT = (DATA + n for n in (0x100, 0x140, 0x180, 0x1000, 0x2100, 0x3400, 0x200, 0x300))


def account():
    p = Program(size=SIZE).put(0x300, b"client\0")
    for _ in range(3):
        for name in ("GetNumOfAccounts", "GetSlotNo", "GetPrincipalId", "GetSimpleAddressId__", "Cancel", "HasNfsAccount", "GetUtcOffset"):
            act(p, name), p.second()
        for slot in (0, 1, 2, 12, 13, 0xFE, 0xFF, 0x101):
            act(p, "IsSlotOccupied", slot), act(p, "GetMiiEx", DATA + 0x400, slot), act(p, "GetUuidEx", DATA + 0x500, slot)
            act(p, "GetParentalControlSlotNoEx", DATA + 0x520, slot), act(p, "GetSimpleAddressIdEx", DATA + 0x530, slot)
            act(p, "GetTransferableIdEx", DATA + 0x540 + 8 * (slot & 15), 0x1234, slot)
        for name in ("GetMii__", "GetMiiName", "GetCountry", "GetTimeZoneId", "GetUuid__"):
            act(p, name, DATA + 0x600)
        for name in ("AcquireIndependentServiceToken__Q2_2nn3actFPcPCc", "AcquireIndependentServiceToken__Q2_2nn3actFPcPCcUibT4"):
            act(p, name, DATA + 0x800, TEXT), act(p, name, DATA + 0x800, DATA + 0x380)
        act(p, "AcquireNexServiceToken", DATA + 0x800)
        act(p, "Initialize")
    for _ in range(4):
        act(p, "Finalize")
    for i, code in enumerate((0, 0xC070FA80, 0xA071FE80, 0x7FFFFFFF, 0x80000000, 0xFFFFFFFF)):
        p.poke(DATA + 0x700, code)
        for call in (act, fp, nfp, olv):
            call(p, "ResultToErrorCode" if call is fp else "GetErrorCode", DATA + 0x700)
        boss(p, "ErrorCode", DATA + 0x700), boss(p, "IsSuccess", DATA + 0x700), boss(p, "GetValue", DATA + 0x700)
    for args in ((0, 0), (0xFFFFFFFF, 0xFFFFFFFF), (0x00DCBFFE, 0xFF7AC000), (0x80000000, 0)):
        acp(p, "ACPConvertNetworkTimeToOSCalendarTime", *args, DATA + 0x900), p.peek(DATA + 0x900), p.peek(DATA + 0x914)
    sleep(p, 3 * SECOND + 12345)
    acp(p, "ACPGetNetworkTime", DATA + 0x940, DATA + 0x948), acp(p, "ACPGetOlvAccesskey", DATA + 0x94C), acp(p, "ACPGetTitleIdOfMainApplication", DATA + 0x950)
    for args in ((0, 0, DATA + 0x1000), (0, 5, DATA + 0x1040), (0, 0, DATA + 0x1001)):
        acp(p, "ACPGetTitleMetaXml", *args)
    acp(p, "ACPGetTitleMetaXml", p.peek(DATA + 0x950), p.peek(DATA + 0x954), DATA + 0x1000)
    for b, d in ((112, 96), (111, 96), (112, 97), (96, 112), (95, 112)):
        acp(p, "ACPMiiWrap", DATA + 0x1000, b, DATA + 0x1100, d), acp(p, "ACPMiiUnwrap", DATA + 0x1000, b, DATA + 0x1100, d)
    done("account", p, (DATA, 0x7000), limit=10**11)
    empty = lambda p: 0
    fault("account-name", empty, "nn_act", "GetMiiName", DATA + 1, stop="service_memory")
    fault("account-text", lambda p: p.put(0x300, b"x" * 40), "nn_act", "AcquireIndependentServiceToken__Q2_2nn3actFPcPCc", DATA, TEXT)
    fault("account-time", empty, "nn_acp", "ACPGetNetworkTime", DATA, DATA + 4)
    fault("account-meta", empty, "nn_acp", "ACPGetTitleMetaXml", 0, 0, HOLE, stop="service_memory")


def ready(p):
    """One named task, a download setting and a play report."""
    p.put(0x300, b"job\0").put(0x320, b"field\0")
    boss(p, "__ct__Q3_2nn4boss4TaskFv", TASK), boss(p, "Initialize__Q3_2nn4boss4TaskFPCc", TASK, TEXT)
    boss(p, "__ct__Q3_2nn4boss15NbdlTaskSettingFv", SETTING), boss(p, "Initialize__Q3_2nn4boss15NbdlTaskSettingFPCcLT1", SETTING, TEXT, 0, 1, 0)
    boss(p, "__ct__Q3_2nn4boss17PlayReportSettingFv", REPORT), boss(p, "Initialize__Q3_2nn4boss17PlayReportSettingFPvUi", REPORT, WORK, 64)
    boss(p, "Initialize__Q2_2nn4bossFv")


REGISTER, IMMEDIATE = "Register__", "RegisterForImmediateRun"


def observe(p, task=TASK):
    for name in ("GetTurnState", "GetResult", "GetHttpStatusCode", "GetContentLength", "IsRegistered"):
        boss(p, name, task, COUNT), p.peek(COUNT)


def tasks():
    p = Program(size=SIZE)
    ready(p)
    boss(p, "__ct__Q3_2nn4boss7TitleIDFUL", DATA + 0x400, 0, 0, 0), boss(p, "__ct__Q3_2nn4boss5TitleFUiQ3_2nn4boss7TitleID", TITLE, USER, DATA + 0x400)
    for value in (0, 1, 0x100):
        boss(p, "SetOptoutFlag", TITLE, value), boss(p, "GetOptoutFlag", TITLE)
    boss(p, "UpdateIntervalSec", TASK, 1), boss(p, REGISTER, TASK, SETTING), boss(p, REGISTER, TASK, SETTING), observe(p)
    boss(p, "UpdateIntervalSec", TASK, 0), boss(p, "UpdateLifeTimeSec", TASK, 0, 0, 0), boss(p, "UpdateIntervalSec", TASK, 1)
    boss(p, "StopScheduling", TASK), boss(p, "Wait__Q3_2nn4boss4TaskFQ3", TASK, 1)
    boss(p, "StartScheduling", TASK, 0), boss(p, "StartScheduling", TASK, 0), observe(p)
    boss(p, "Wait__Q3_2nn4boss4TaskFUi", TASK, 999, 1), boss(p, "Wait__Q3_2nn4boss4TaskFUi", TASK, 0, 1), boss(p, "Wait__Q3_2nn4boss4TaskFUi", TASK, 5, 2)
    boss(p, "Wait__Q3_2nn4boss4TaskFUi", TASK, 1001, 1), observe(p)
    sleep(p, 5 * SECOND // 2), observe(p), boss(p, "UpdateLifeTimeSec", TASK, 0, 0, 3), boss(p, "UpdateIntervalSec", TASK, 2), sleep(p, 2 * SECOND), observe(p)
    boss(p, "StopScheduling", TASK), observe(p), boss(p, "Run", TASK, 0), sleep(p, 2 * SECOND), observe(p)
    # The registration expires before its next turn.
    boss(p, REGISTER, TASK, SETTING), boss(p, "UpdateIntervalSec", TASK, 9), boss(p, "StartScheduling", TASK, 0), boss(p, "UpdateLifeTimeSec", TASK, 0, 0, 1)
    boss(p, "Wait__Q3_2nn4boss4TaskFQ3", TASK, 1), observe(p)
    # A report of either account, with and without permission.
    for i, value in ((1, 5), (2, 6), (1, 7), (0xFFFFFFFF, 8)):
        boss(p, "Set__Q3_2nn4boss17PlayReportSettingFUiT1", REPORT, i, value), boss(p, "Set__Q3_2nn4boss17PlayReportSettingFPCcUi", REPORT, DATA + 0x320, value)
    for user in (0, USER, 5):
        boss(p, "Initialize__Q3_2nn4boss4TaskFPCcUi", TASK, TEXT, user), boss(p, IMMEDIATE, TASK, REPORT), observe(p)
        boss(p, "GetTaskIdList", DATA + 0x500, 4, COUNT, 0, user), p.peek(COUNT)
    p.poke(WORK, 0), boss(p, "Unregister", TASK), boss(p, IMMEDIATE, TASK, REPORT)
    boss(p, "Finalize"), observe(p), boss(p, "Initialize__Q2_2nn4bossFv"), observe(p)
    done("tasks", p, (DATA, 0x7000), limit=10**12)

    p = Program(size=SIZE)
    ready(p)
    names = [b"\xff", b"aZ", b"a", b"abcdefg"] + [b"id%03d" % i for i in range(130)]
    for i, name in enumerate(names):
        p.put(0x4000 + 8 * i, name.ljust(8, b"\0"))
        boss(p, "Initialize__Q3_2nn4boss4TaskFPCcUi", TASK, DATA + 0x4000 + 8 * i, USER if i % 3 == 2 else 0), boss(p, IMMEDIATE, TASK, SETTING)
    for args in ((128, 0, 0), (1, 1, 0), (128, 40, USER), (2, -1, 0), (129, 0, 0), (1, 0, 9), (0, 0, 0)):
        boss(p, "GetTaskIdList", DATA + 0x5000, args[0], COUNT, args[1], args[2]), p.peek(COUNT), p.peek(DATA + 0x5000), p.peek(DATA + 0x5008)
    done("task-list", p, (DATA, 0x7000))

    # Waiters on other threads see the first change, whatever then happens to the name.
    for i, change in enumerate(("StopScheduling", "Unregister", "Finalize", "Run", "UpdateLifeTimeSec")):
        p = Program(size=SIZE)
        ready(p)
        boss(p, REGISTER, TASK, SETTING), boss(p, "UpdateIntervalSec", TASK, 1), boss(p, "StartScheduling", TASK, 0)
        waits = [p.routine(lambda p: (boss(p, "Wait__Q3_2nn4boss4TaskFQ3", TASK, 1), p.poke(DATA + 0x600, 77), p.value(4, DATA + 0x604), p.code.append(0x90640000))),
                 p.routine(lambda p: (boss(p, "Wait__Q3_2nn4boss4TaskFUi", TASK, 999, 1), p.poke(DATA + 0x608, 78), p.value(4, DATA + 0x60C), p.code.append(0x90640000)))]
        for core, target in zip((0, 2), waits):
            p.call("OSRunThread", p.call("OSGetDefaultThread", core), target, 0, 0)
        sleep(p, 100)
        boss(p, change, TASK, 0, 0, 1)
        if change == "Run":
            boss(p, "Unregister", TASK)
        sleep(p, 100), p.peek(DATA + 0x600), p.peek(DATA + 0x604), sleep(p, 2 * SECOND)
        done(f"task-wait-{i}", p, (DATA + 0x600, 16), limit=10**11)
    # A thread that ends inside its wait no longer counts.
    p = Program(size=SIZE)
    ready(p)
    boss(p, REGISTER, TASK, SETTING), boss(p, "UpdateIntervalSec", TASK, 1), boss(p, "StartScheduling", TASK, 0), boss(p, "Wait__Q3_2nn4boss4TaskFQ3", TASK, 1)
    boss(p, "Finalize"), boss(p, "Wait__Q3_2nn4boss4TaskFQ3", TASK, 1)
    done("task-again", p, limit=10**11)
    fault("task-table", ready, "nn_boss", "GetResult", OTHER, 0)
    fault("task-output", ready, "nn_boss", "GetResult", TASK, TASK + 4)
    fault("task-report-inside", ready, "nn_boss", "Initialize__Q3_2nn4boss17PlayReportSettingFPvUi", REPORT, REPORT + 64, 64)
    fault("task-report-size", ready, "nn_boss", "Initialize__Q3_2nn4boss17PlayReportSettingFPvUi", REPORT, WORK, 0x19001)
    fault("task-list-output", ready, "nn_boss", "GetTaskIdList", DATA + 0x400, 2, DATA + 0x408, 0, 0)
    fault("task-setting-table", ready, "nn_boss", REGISTER, TASK, DATA + 0x4000)
    fault("task-free", ready, "nn_boss", "__dt__Q3_2nn4boss4TaskFv", TASK, 0x40)


def objects():
    """Constructors and deleting destructors through both the standard and a guest allocator."""
    builds = [k for m in ("nn_boss", "nn_olv") for k in symbols(m) if SLOTS[k] < SINCE and ":__ct__" in k and "FUi" not in k and "Q2_2nn6Result" not in k]
    drops = [k for m in ("nn_boss", "nn_olv") for k in symbols(m) if SLOTS[k] < SINCE and ":__dt__" in k]
    p = Program(size=SIZE)
    for name in builds:
        at = p.call(name, 0)
        p.call(name, FREE), p.peek(FREE), p.peek(FREE + 0xC), p.peek(at)
    for name in drops:
        p.call(name, 0, 0x40)
    for new, drop in (("TaskFv", "TaskFv"), ("TitleFv", "TitleFv"), ("NbdlTaskSettingFv", "NbdlTaskSettingFv"), ("PlayReportSettingFv", "PlayReportSettingFv")):
        ct, dt = (next(k for k in symbols("nn_boss") if f":__{x}__" in k and k.endswith(n)) for x, n in (("ct", new), ("dt", drop)))
        at = p.call(ct, 0)
        p.call(dt, at, 0x40), p.call(ct, 0), p.call(ct, FREE), p.call(dt, FREE, 0)
    p.call("MEMAllocFromDefaultHeap", 16)
    done("objects", p, (FREE, 0x13000), limit=20_000_000)

    p = Program(size=SIZE)
    take = p.routine(result=FREE)
    give = p.routine(lambda p: boss(p, "__ct__Q3_2nn4boss4TaskFv", FREE + 0x100), result=3, tag=1)
    none = p.routine(result=0, tag=2)
    p.poke(0x01400000, take).poke(0x01400008, give)
    for name in builds:
        p.call(name, 0)
    at = boss(p, "__ct__Q3_2nn4boss4TaskFv", 0)
    boss(p, "__dt__Q3_2nn4boss4TaskFv", at, 0x40), p.peek(FREE + 0x18), p.peek(FREE + 0x118)
    p.poke(0x01400000, none), boss(p, "__ct__Q3_2nn4boss4TaskFv", 0)
    done("objects-guest", p, (FREE, 0x13000), limit=20_000_000)
    for i, answer in enumerate((FREE + 2, HOLE, DATA + SIZE - 8, 0x01400000)):
        p = Program(size=SIZE)
        p.poke(0x01400000, p.routine(result=answer))
        boss(p, "__ct__Q3_2nn4boss4TaskFv", 0)
        done(f"objects-answer-{i}", p, stop="service_memory")
    for i, target in enumerate((DATA, 0, 0x01000010, 0x01400000)):
        fault(f"objects-cell-{i}", lambda p: p.poke(0x01400000, target), "nn_boss", "__ct__Q3_2nn4boss4TaskFv", 0)


def friends():
    login = "LoginAsync"
    request = "AddFriendRequestAsync"
    for i in range(4):
        p = Program(size=SIZE)
        read = lambda p: (p.value(9, 0x014B0000), p.code.extend([0x80690000]), p.keep(), p.call("OSGetCurrentThread"), i & 1 and fp(p, login, p_plain, 9), i & 2 and fp(p, "Finalize"))
        p_plain = p.routine(tag=1)
        late = p.routine(read, tag=2)
        fp(p, login, late, 1), fp(p, "Initialize"), fp(p, login, 0, 1), fp(p, "Initialize")
        p.call("OSDisableInterrupts")
        for k in range(17):
            fp(p, login, p_plain if k else late, k)
        fp(p, request, 7, 0, 0, 0, 0, late, 5), fp(p, "AddBlackListAsync", 0, late, 5), fp(p, "AddBlackListAsync", 3, late, 5)
        p.call("OSRestoreInterrupts", 1), sleep(p, 40)
        fp(p, "AddBlackListAsync", 3, late, 5), fp(p, request, 7, 0, 0, 0, 0, p_plain, 6), sleep(p, 5), p.call("OSIsAddressValid", 0x014B0000)
        fp(p, "Finalize"), fp(p, "Finalize"), fp(p, "Finalize"), sleep(p, 5)
        done(f"friends-{i}", p)
    p = Program(size=SIZE)
    fp(p, "Initialize")
    again = p.routine(tag=1)
    worker = p.routine(lambda p: fp(p, login, again, 3))
    p.call("OSRunThread", p.call("OSGetDefaultThread", 2), worker, 0, 0), sleep(p, 50), p.call("OSCancelAlarms", 0)
    done("friends-worker", p, stop=None)
    p = Program(size=SIZE)
    leave = p.routine(lambda p: p.call("OSExitThread", 7))
    later = p.routine(lambda p: (sleep(p, 9), fp(p, login, again, 1), p.call("_Exit", 12)))
    fp(p, "Initialize"), p.call("OSRunThread", p.call("OSGetDefaultThread", 2), later, 0, 0), fp(p, login, leave, 1), fp(p, login, leave, 2), sleep(p, 100)
    done("friends-exit", p, stop=None)
    fault("friends-target", lambda p: 0, "nn_fp", login, DATA)
    fault("friends-text", lambda p: p.put(0x300, b"ab" * 200), "nn_fp", request, 1, 0, TEXT)
    fault("friends-text-end", lambda p: 0, "nn_fp", "UpdateGameModeDescription", 0xFFFFFFFE, stop="service_memory")


def figures():
    event, second = DATA + 0x400, DATA + 0x424
    p = Program(size=SIZE)
    states = ("GetNfpState", "StartDetection", "StartDetection", "GetNfpState", "StopDetection", "StopDetection", "Mount__", "GetNfpState")
    for _ in range(2):
        for name in states:
            nfp(p, name)
        nfp(p, "SetActivateEvent", event), nfp(p, "Initialize__")
        for a, d in ((event, second), (event, event), (event + 4, second + 4), (second + 0x40, event)):
            nfp(p, "SetActivateEvent", a), nfp(p, "SetDeactivateEvent", d)
        p.call("OSInitEvent", event, 1, 0), nfp(p, "SetDeactivateEvent", event)
    nfp(p, "Finalize"), nfp(p, "Finalize")
    done("figures", p, (DATA, 0x7000))


def communities():
    init, new = DATA + 0x400, "__ct__Q3_2nn3olv15InitializeParamFv"
    lists, topic, count = DATA + 0x1000, DATA + 0x2000, DATA + 0x3000
    p = Program(size=SIZE)
    p.poke(init, 1)
    olv(p, new, init), olv(p, "Initialize", 0), olv(p, "Initialize", init), olv(p, "SetWork", init, FREE, 0xFFFF), olv(p, "SetWork", init, 0, 0x10000)
    olv(p, "SetWork", init, DATA, 0x10000), olv(p, "SetWork", init, FREE, 0x10000), olv(p, "Initialize", init), olv(p, "SetFlags__Q3_2nn3olv15", init, 1)
    p.poke(init + 0x10, 1), olv(p, "Initialize", init), p.poke(init + 0x10, 0)
    calls = lambda: [olv(p, n, a) for n in ("Cancel", "GetResultByPostApp", "SwitchToOnlineMode", "GetResultWithUploaded") for a in (0, FREE + 0x20000)]
    calls(), olv(p, "Initialize", init), olv(p, "Initialize", init), olv(p, "Initialize", 0), calls()
    olv(p, "__ct__Q3_2nn3olv30DownloadCommunityDataListParamFv", lists)
    for value in (0, 1, -1, 5):
        olv(p, "SetCommunityId__Q3_2nn3olv30", lists, value), olv(p, "SetCommunityDataMaxNum", lists, value), olv(p, "SetPostDataMaxNum", lists, value)
        olv(p, "SetFlags__Q3_2nn3olv30", lists, value), p.poke(lists + 0xC, value)
        for args in ((FREE, count, 1, lists), (0, count, 1, lists), (FREE, 0, 1, lists), (FREE, count, 0, lists), (FREE, count, 1, 0)):
            olv(p, "DownloadCommunityDataList", *args), olv(p, "DownloadPostDataList", topic, *args), olv(p, "DownloadPostDataList", 0, *args)
    for kind, field in (("19StartPortalAppParam", "19"), ("37UploadDirectMessageDataByPostAppParam", "37")):
        olv(p, f"__ct__Q3_2nn3olv{kind}Fv", DATA + 0x500)
        for user in (0, 5, -1):
            olv(p, f"SetUserPid__Q3_2nn3olv{field}", DATA + 0x500, user), olv(p, "StartPortalApp", DATA + 0x500 * (field == "19") + 0x520 * (field != "19"))
    olv(p, "UploadDirectMessageDataByPostApp", DATA + 0x500), olv(p, "UploadDirectMessageDataByPostApp", 0)
    for i, (flags, length) in enumerate(((0, 4), (4, 4), (4, 0x400), (4, 0x401), (4, 0))):
        p.poke(FREE, flags).poke(FREE + 0x714, length).poke(FREE + 0x314, 0x01020304)
        for args in ((topic, count, 8), (topic, 0, 0x400), (0, count, 8), (topic, count, 0)):
            olv(p, "GetAppData", FREE, *args), p.peek(count), p.peek(topic)
    olv(p, "GetCommunityId", FREE), olv(p, "Finalize"), olv(p, "Finalize")
    done("communities", p, (DATA, 0x7000), limit=10_000_000)
    # The session ends with its work area.
    p = Program(size=SIZE)
    olv(p, new, init), olv(p, "SetFlags__Q3_2nn3olv15", init, 1)
    work = p.call("MEMAllocFromDefaultHeap", 0x10000)
    olv(p, "SetWork", init, work, 0x10000), olv(p, "Initialize", init), olv(p, "Cancel"), p.call("MEMFreeToDefaultHeap", work), olv(p, "Cancel"), olv(p, "Initialize", 0)
    done("communities-free", p)
    fault("communities-array", lambda p: 0, "nn_olv", "DownloadCommunityDataList", FREE, 0, 0xFFFFFFFF, 0, stop="service_memory")
    fault("communities-overlap", lambda p: 0, "nn_olv", "DownloadCommunityDataList", FREE, FREE + 4, 1, 0)
    fault("communities-table", lambda p: 0, "nn_olv", "GetPostId", FREE)


def random_accounts(seed):
    init, targets = DATA + 0x6000, []

    def prepare(p):
        ready(p)
        targets.extend([0, p.routine(tag=1)])
        targets.append(p.routine(lambda p: fp(p, "LoginAsync", targets[1], 3), tag=2))
        act(p, "Initialize"), fp(p, "Initialize"), nfp(p, "Initialize__"), boss(p, "__ct__Q3_2nn4boss5TitleFv", TITLE)
        for name in ("16UploadedPostData", "19UploadPostDataParam", "28UploadPostDataByPostAppParam", "37UploadDirectMessageDataByPostAppParam"):
            olv(p, f"__ct__Q3_2nn3olv{name}Fv", FREE + 0x10000 + 0x10 * int(name[:2]))
        olv(p, "__ct__Q3_2nn3olv15InitializeParamFv", init), olv(p, "SetWork", init, FREE, 0x10000), olv(p, "SetFlags__Q3_2nn3olv15", init, 1), olv(p, "Initialize", init)

    at = lambda n: [FREE + 0x10000 + 0x10 * n]
    places = {"Task": [TASK], "Title": [TITLE], "NbdlTaskSetting": [SETTING], "PlayReportSetting": [REPORT], "TaskSetting": [SETTING, REPORT], "InitializeParam": [init],
              "UploadedPostData": at(16), "UploadPostDataParam": at(19), "UploadPostDataByPostAppParam": at(28), "UploadDirectMessageDataByPostAppParam": at(37),
              "UploadParamBase": at(19) + at(28), "UploadedDataBase": at(16), "DownloadedCommunityData": [FREE + 0x20000], "DownloadedPostData": [FREE + 0x20000], "": [TEXT, COUNT, 0] + [DATA + 0x4000 + 0x140 * n for n in range(20)]}
    modules = [("nn_boss",), ("nn_fp", "nn_nfp", "nn_act"), ("nn_olv",), ("nn_boss", "nn_fp", "nn_olv")][seed % 4]
    r = random.Random(seed)
    # Destroying the shared objects or allocating in a loop would end most programs early. The
    # reference fails for the network name of a local user.
    names = [k for k in symbols(*modules) if SLOTS[k] < SINCE and ":GetAccountId__" not in k and (":__dt__" not in k and "Finalize" not in k or r.random() < .1)]
    sweep("accounts", names, places, [0, 0, 1, 1, 2, 4, 5, 96, 100, 112, USER, 0xFFFFFFFF], seed, 60, prepare, routines=targets, ranges=((FREE, 0x100),))


dialog = service("erreula")
ARG, INFO, SAMPLES, VIEW = DATA + 0x100, DATA + 0x200, DATA + 0x800, DATA + 0x1000
QUERIES = [k for k in symbols("erreula") if ":ErrEulaGet" in k or ":ErrEulaIs" in k]
STICK = [0x800, 0x400, 0x8000, 0x4000, 0xC000, 0xC00, 0x8400, 0x8800, 0]


def utf16(text):
    return text.encode("utf-16-be", "surrogatepass") + b"\0\0"


def samples(p):
    """Records for the GamePad and four Remotes, and tables that select or leave them out."""
    p.put(0x200, *(SAMPLES + 0x100 * i for i in range(5)))
    p.put(0x220, 0, *(SAMPLES + 0x100 * i for i in range(1, 5))).put(0x240, SAMPLES, 0, 0, 0, 0)


def press(p, source, keys, table=INFO):
    # The reference reads one record only.
    for i in range(5):
        p.poke(SAMPLES + 0x100 * i + 4, 0)
    p.poke(SAMPLES + (0 if source == 4 else 0x100 * (source + 1)) + 4, keys)
    dialog(p, "ErrEulaCalc", table)
    # Without this call the reference takes the panel down at the decision, and the port does not.
    if keys & (0xC000 if source == 4 else 0xC00):
        dialog(p, "ErrEulaDisappearError")


def status(p):
    for name in QUERIES:
        p.call(name, 5)


def dialogs(seed):
    r = random.Random(seed)
    p = Program(size=SIZE)
    samples(p)
    texts = ["", "Left", "abcdefghijklmno\U0001F42Cmore", "x" * 37 + "\U0001F42Cend", "\ud800A\udc01\ud803", "y" * 100]
    places = [0]
    for i, text in enumerate(texts):
        places.append(DATA + 0x2000 + 0x100 * i)
        p.put(0x2000 + 0x100 * i, utf16(text))
    for i in range(12):
        p.put(0x3000 + 0x40 * i, r.randrange(4), r.randrange(3), r.choice([4, 4, 4, 0, 1, 3]), 9, r.choice([0, 5, -17, -2**31]), 9, *(r.choice(places) for _ in range(4)), 9)
    if seed % 7 == 0:
        dialog(p, "ErrEulaAppearError", HOLE), dialog(p, "ErrEulaCalc", HOLE), status(p)
    dialog(p, "ErrEulaCreate", VIEW, r.randrange(6), r.randrange(12), 0)
    source = 4
    for _ in range(60):
        k = r.random()
        if k < .15:
            index = r.randrange(12)
            source = int.from_bytes(p.data[0x3008 + 0x40 * index:0x300C + 0x40 * index], "big")
            dialog(p, "ErrEulaAppearError", DATA + 0x3000 + 0x40 * index)
        elif k < .75:
            press(p, source, r.choice(STICK if source == 4 else [1, 2, 3, 0x800, 0x400, 0xC02, 0x801, 0]), r.choice([INFO] * 6 + [DATA + 0x220, DATA + 0x240]))
        elif k < .8:
            source = r.randrange(5)
            dialog(p, "ErrEulaSetControllerRemo", source)
        else:
            name = r.choice(["ErrEulaDisappearError", "ErrEulaAppearHomeNixSign", "ErrEulaDisappearHomeNixSign", "ErrEulaDrawTV", "ErrEulaDrawDRC", "ErrEulaChangeLang", "ErrEulaDestroy", "ErrEulaCreate", "ErrEulaSetVersion", "ErrEulaPlayAppearSE"])
            dialog(p, name, *((VIEW, 1, 1, 0) if name == "ErrEulaCreate" else (VIEW,) if "Sign" in name else (r.randrange(12),)))
        if r.random() < .1:
            p.poke(SAMPLES + 0x50, r.choice([0, 0x01000000])), p.poke(SAMPLES + 0x15C, r.choice([0, 0x00FF0000, 0xFF00FFFF]))
        status(p)
    dialog(p, "ErrEulaJump", DATA, 5)
    done(f"dialog-{seed}", p)


def dialog_faults():
    make = lambda p: (samples(p), dialog(p, "ErrEulaCreate", VIEW, 1, 1, 0))
    for i, (offset, value, stop) in enumerate(((0, 4, "service_argument"), (4, 3, "service_argument"), (8, 6, "service_argument"), (0x18, HOLE, "service_memory"), (0x24, DATA + 1, "service_memory"),
                                               (0x1C, DATA + 0x10000, "service_argument"), (0x20, 0xFFFFFFFE, "service_memory"), (0x18, DATA + SIZE - 4, "service_memory"))):
        def prepare(p):
            make(p)
            p.put(0x100, 3, 2, 4, 0, 5, 0, 0, 0, 0, 0).put(0x10000, b"ab" * 3000).put(SIZE - 4, b"abcd")
            p.poke(ARG + offset, value)
        fault(f"dialog-record-{i}", prepare, "erreula", "ErrEulaAppearError", ARG, stop=stop if offset != 0x18 or value == HOLE else None)

    def visible(p):
        make(p)
        p.put(0x100, 3, 2, 4, 0, 5, 0, 0, 0, 0, 0)
        dialog(p, "ErrEulaAppearError", ARG), dialog(p, "ErrEulaCalc", HOLE)
    for i, (word, stop) in enumerate(((SAMPLES + 2, "service_memory"), (HOLE, "service_memory"), (DATA + SIZE - 0xA0, None))):
        fault(f"dialog-sample-{i}", lambda p: (visible(p), p.poke(INFO, word)), "erreula", "ErrEulaCalc", INFO, stop=stop)
    fault("dialog-table", visible, "erreula", "ErrEulaCalc", INFO + 1, stop="service_memory")
    fault("dialog-language", make, "erreula", "ErrEulaChangeLang", 12), fault("dialog-region", lambda p: 0, "erreula", "ErrEulaCreate", VIEW, 6, 0, 0)
    fault("dialog-client", lambda p: 0, "erreula", "ErrEulaCreate", VIEW, 1, 0, HOLE, stop="service_memory")
    fault("dialog-jump", lambda p: 0, "erreula", "ErrEulaJump", HOLE, 4, stop="service_memory")


TV_IMAGE, PAD_IMAGE = FREE + 0x100000, FREE + 0x300000


def screens(p):
    p.put(0x700, 1, DATA + 0x40000, 2, 0x2000, 0)
    p.call("ProcUIInit", SLOTS["coreinit:OSSavesDone_ReadyToRelease"]), p.call("GX2Init", DATA + 0x700)
    p.call("GX2SetTVBuffer", TV_IMAGE, 0x12C000, 1, 0x1A, 1), p.call("GX2SetDRCBuffer", PAD_IMAGE, 0x32A000, 2, 0x41A, 1)
    p.call("GX2SetTVEnable", 1), p.call("GX2SetDRCEnable", 1)
    p.poke(TV_IMAGE, 0x40109000).poke(PAD_IMAGE, 0x112F5D00)


def show(p, *draws):
    for name in draws:
        p.call(name)
    p.call("GX2MarkScanBufferCopied", 1), p.call("GX2MarkScanBufferCopied", 4), p.call("GX2SwapScanBuffers"), p.call("GX2Flush"), p.call("GX2WaitForVsync")


def dialog_pictures():
    p = Program(size=SIZE)
    samples(p)
    for i, text in enumerate(("Title \U0001F42C text", "A body of forty cells that must be clipped", "Yes", "Never")):
        p.put(0x2000 + 0x100 * i, utf16(text))
    p.put(0x100, 3, 2, 4, 0, -17, 0, DATA + 0x2100, DATA + 0x2200, DATA + 0x2300, DATA + 0x2000).put(0x140, 0, 0, 4, 0, 1234567, 0, 0, 0, 0, 0)
    tv, drc = named("erreula", "ErrEulaDrawTV"), named("erreula", "ErrEulaDrawDRC")
    dialog(p, "ErrEulaCreate", VIEW, 1, 1, 0), dialog(p, "ErrEulaAppearError", ARG), p.call(tv), screens(p), show(p), show(p, tv, drc)
    dialog(p, "ErrEulaCalc", 0), press(p, 4, 0x400), dialog(p, "ErrEulaAppearHomeNixSign", VIEW), show(p, drc, tv)
    p.call(tv), dialog(p, "ErrEulaDisappearHomeNixSign"), show(p)
    dialog(p, "ErrEulaAppearError", DATA + 0x140), show(p, drc, tv), dialog(p, "ErrEulaDisappearError"), p.call(tv), dialog(p, "ErrEulaCalc", 0), show(p, tv)
    pictures.append(("dialog-pictures", p.image((DATA, 0x7000)), 10**10))


pictures = []


def compare_picture(exe, original, name, image, limit):
    """The saved frames of both runners hold the same pixels."""
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as folder:
        path = Path(folder) / name / "Test.rpx"
        path.parent.mkdir()
        path.write_bytes(image)
        frames = []
        for runner in (exe, original):
            out = Path(folder) / runner.name
            out.mkdir()
            report = execute(runner, path, limit, ["--png", out, ",".join(map(str, range(12)))])
            assert report["stop"] == "returned", (name, report.get("fault") or report["stop"])
            frames.append({f.name: pixels(f.read_bytes()) for f in out.iterdir()})
    different = len(set(frames[1].values()))
    same = frames[0] == frames[1] and different > 3
    print(name, len(frames[1]), "frames,", different, "different,", "match" if same else "DIFFER")
    return same


def pixels(png):
    data, at, size = b"", 8, None
    while at < len(png):
        length, kind = struct.unpack_from(">I4s", png, at)
        if kind == b"IHDR":
            size = png[at + 8:at + 21]
        if kind == b"IDAT":
            data += png[at + 8:at + 8 + length]
        at += length + 12
    width, height, depth, colour = struct.unpack(">IIBB", size[:10])
    step = {2: 3, 6: 4}[colour]
    row = 1 + step * width
    raw, last, out = zlib.decompress(data), bytes(row - 1), []
    assert depth == 8 and len(raw) == row * height
    for y in range(height):
        line, how = bytearray(raw[y * row + 1:(y + 1) * row]), raw[y * row]
        if how:
            for i in range(len(line)):
                left, up, corner = line[i - step] if i >= step else 0, last[i], last[i - step] if i >= step else 0
                near = min((left, up, corner), key=lambda v: abs(left + up - corner - v))
                line[i] = line[i] + (0, left, up, (left + up) // 2, near)[how] & 255
        last = bytes(line)
        out.append(last if step == 3 else bytes(v for i, v in enumerate(last) if i % 4 != 3))
    return size[:8] + b"".join(out)


KEYS = DATA + 0x10000
PAGE = 0x01700000
KEY_INFO = VIEW + 0x40
KEY_QUERIES = [k for k in symbols("swkbd") if re.search(":Swkbd(Is|GetState|GetInput)", k)]
PAD_KEYS = [0x800, 0x400, 0x200, 0x100, *[0x8000] * 14, 0x4000, 8, 4, 4, 0x2000, 0x1000, 0x20, 0x10, 0x80, 0x40, 0]
REMOTE_KEYS = [1, 2, 4, 8, *[0x800] * 10, 0x400, 0x10, 0x1000, 0x200, 0x100, 0]
CLASSIC_KEYS = [1, 2, 4, 8, 0x10, 0x10, 0x20, 0x40, 0x80, 0x200, 0x400, 0x1000, 0x2000, 0x4000, 0x8000]
keyboard = service("swkbd")


def float_word(value):
    return struct.pack(">f", value)


def record(r, texts, receivers):
    """The words of one appearance. The first part also opens a keyboard without its own form."""
    words = [0] * 0x38
    words[0:6] = r.choice([0, 1, 2, 3, 4, 7, 9, 11, 20]), r.choice([4, 4, 4, 4, 0, 1, 3]), r.choice([0, 0, 0, 0, 1, 2, 2, 3]), 0x7FFFF, r.randrange(20), r.choice([0, 1, 2, 3, 9])
    words[7], words[8] = r.choice(texts[:6]), r.choice([0, 0x00210040, 0x263AD800, 0x002D0061])
    words[9], words[10], words[0x28] = r.choice([0, 0x01000000, 0xFF000000, 0xFF000000]), r.choice([0, 0, 1]), r.choice([0, 0x01000000])
    words[0x2A:0x30] = r.choice(receivers)
    words[0x30:0x38] = r.randrange(2), r.choice([-1, 0, 2, 40, 3000]), r.choice(texts), r.choice(texts[:6]), r.choice([-1, -1, 0, 1, 7, 20, 3000]), r.choice([0, 0, 0, 1, 2]), 0, r.choice([0, 0x01000100, 0x01010100, 0x00000100])
    return words


def prepare_keys(p, r, routines):
    """Texts, receivers, samples and 24 appearances. Returns the texts, the receivers and the appearances."""
    samples(p)
    texts = [0]
    for i, text in enumerate(["", "Go", "abcdefghijklmno\U0001F42Cmore", "pearl", "pe", "one pearl", "a\U0001F42Cb\U0001F42C", "\ud800A\udc01\ud803", "x" * 37 + "\U0001F42Cend", "12-3", "line\nnext", "z" * 1000]):
        at = 0x11000 + 0x100 * i
        p.put(at, utf16(text))
        texts.append(DATA + at)
    receivers = [(0, 0, 0, 7, 7, 7)]
    for i in range(8):
        thing, table, buffer = KEYS + 0x3800 + 0x40 * i, KEYS + 0x3C00 + 0x40 * i, KEYS + 0x4000 + 0x100 * i
        p.put(thing - DATA, table).put(table - DATA, 1, 2, 3, r.choice(routines)).put(buffer - DATA, utf16(r.choice(["", "xy", "word", "\U0001F42Cq", "pe"])))
        receivers.append((thing if i % 4 != 1 else 0, buffer if i % 4 != 2 else 0, r.choice([5, 9, 40, 128]) if i % 4 != 2 else 0, r.choice([-1, -1, 3, 20]), r.choice([-1, 0, 2]), r.choice([-1, -1, 0, 1])))
    for i, words in enumerate(receivers):
        p.put(0x13400 + 0x20 * i, *words)
    records = [record(r, texts, receivers) for _ in range(24)]
    for i, words in enumerate(records):
        p.put(0x15000 + 0x100 * i, *words)
    return texts, [KEYS + 0x3400 + 0x20 * i for i in range(len(receivers))], records


def key_status(p, short=False):
    for name in KEY_QUERIES if not short else KEY_QUERIES[:1]:
        p.call(name, KEYS + 0x3800 if "Target" in name else 0)
    keyboard(p, "SwkbdGetDrawStringInfo", KEY_INFO), keyboard(p, "SwkbdGetKeyboardCondition", KEY_INFO + 0x20)
    for at in (*range(KEY_INFO, KEY_INFO + 0x28, 4), PAGE, PAGE + 4, PAGE + 16):
        p.peek(at)


def key_sample(p, r, source):
    """One random sample for this controller, and a step."""
    at = SAMPLES + (0 if source == 4 else 0x100 * (source + 1))
    p.poke(at + 4, 0 if r.random() < .1 else r.choice(PAD_KEYS if source == 4 else REMOTE_KEYS) | (r.choice(PAD_KEYS) if source == 4 and r.random() < .1 else 0))
    if source == 4:
        touching = r.random() < .3
        x, y = r.choice([(r.randrange(290, 1000), r.randrange(300, 460)), (r.randrange(1400), r.randrange(800))])
        p.poke(at + 0x50, x | (0x01000000 if r.random() < .02 else 0)).poke(at + 0x54, y << 16 | (r.choice([1, 1, 1, 2]) if touching else 0)).poke(at + 0x58, 0x10000 if r.random() < .05 else 0)
    else:
        kind = r.choice([0, 0, 1, 2, 7, 0x1F, 5])
        p.poke(at + 0x5C, kind << 24 | (0x10000 if r.random() < .02 else 0) | r.choice([0, 0x100, 0x200, 0xFF00]))
        p.poke(at + 0x64, r.choice(CLASSIC_KEYS)) if kind in (2, 7, 0x1F) else None
        for offset, reach in (0x20, .4), (0x24, .2):
            p.value(11, at + offset), p.value(12, int.from_bytes(float_word(r.choice([r.uniform(-reach, reach)] * 6 + [0, 1e-30, -1e-30, 1, -1, 1.01, float("nan")])), "big"))
            p.code.append(0x918B0000)
    keyboard(p, "SwkbdCalc", INFO)


def key_routines(p):
    """Edit callbacks that only look, that write a new text, that reopen the keyboard, and one ordinary service."""
    def look(p):
        p.peek(0x0170FF00), p.peek(0x0170FF04), key_status(p, True), keyboard(p, "SwkbdCalc", 1)

    def rewrite(p):
        look(p), keyboard(p, "SwkbdSetInputFormString", KEYS + 0x1100), p.poke(KEYS + 0x4000, 0x00700071)

    def reopen(p):
        look(p), keyboard(p, "SwkbdDestroy"), keyboard(p, "SwkbdCreate", VIEW, 2, 0, 0), keyboard(p, "SwkbdAppearInputForm", KEYS + 0x5000), keyboard(p, "SwkbdCalc", 1)
    return [p.routine(build, tag=i) for i, build in enumerate((look, rewrite, reopen))] + [0, SLOTS[named("swkbd", "SwkbdIsSelectCursorActive")]]


def key_step(p, r, state, texts, receivers, records):
    """One random action. `state` is the controller of the last appearance."""
    def appear():
        index = r.randrange(len(records))
        state[0] = records[index][1]
        keyboard(p, r.choice(["SwkbdAppearInputForm"] * 2 + ["SwkbdAppearKeyboard"]), KEYS + 0x5000 + 0x100 * index), keyboard(p, "SwkbdCalc", 1)

    k = r.random()
    if k < .04:
        keyboard(p, r.choice(["SwkbdDisappearInputForm", "SwkbdDisappearKeyboard"]))
    elif k < .06:
        keyboard(p, "SwkbdDestroy"), keyboard(p, "SwkbdCreate", VIEW, r.randrange(6), 0, 0), appear()
    elif k < .2:
        # A decision ends here: close either kind, then open again.
        keyboard(p, "SwkbdDisappearInputForm"), keyboard(p, "SwkbdDisappearKeyboard"), keyboard(p, "SwkbdCalc", INFO), appear()
    elif k < .72:
        key_sample(p, r, state[0])
    elif k < .74:
        state[0] = r.randrange(5)
        keyboard(p, "SwkbdSetControllerRemo", state[0])
    elif k < .8:
        keyboard(p, r.choice(["SwkbdSetCursorPos", "SwkbdSetSelectFrom"]), r.choice([-5, -1, 0, 1, 2, 3, 16, 5000]))
    elif k < .84:
        keyboard(p, "SwkbdSetInputFormString", r.choice(texts[1:]))
    elif k < .87:
        keyboard(p, "SwkbdSetReceiver", r.choice(receivers))
    elif k < .95:
        keyboard(p, r.choice(["SwkbdCalcSubThreadFont", "SwkbdCalcSubThreadPredict", "SwkbdCalcSubThreadPredict"]))
    else:
        name = r.choice(["SwkbdConfirmUnfixAll", "SwkbdInactivateSelectCursor", "SwkbdInitLearnDic", "SwkbdMuteAllSound", "SwkbdSetEnableOkButton", "SwkbdSetEnableOkButton", "SwkbdSetUserControllerEventObj", "SwkbdSetUserSoundObj", "SwkbdSetVersion", "SwkbdDrawTV"])
        keyboard(p, name, r.choice([0, KEYS + 0x10000]) if "Dic" in name else r.choice([0, KEYS + 0x3800]) if "User" in name else r.choice([0, 1, 1, 0x80, 0x100]))


def keyboards(seed):
    r = random.Random(seed)
    p = Program(size=SIZE)
    routines = key_routines(p)
    parts = prepare_keys(p, r, routines)
    keyboard(p, "SwkbdCreate", VIEW, r.choice([1, 2, 2, r.randrange(6)]), 0, 0)
    state = [4]
    for _ in range(140):
        key_step(p, r, state, *parts)
        key_status(p)
    done(f"keyboard-{seed}", p, (PAGE, 0x1000), (KEYS + 0x3400, 0x1C00), limit=30_000_000)


def keyboard_pictures(seed):
    r = random.Random(f"pictures-{seed}")
    p = Program(size=SIZE)
    parts = prepare_keys(p, r, [0])
    p.put(0x15000, 1, 4, 0, 0, 0, 0)
    keyboard(p, "SwkbdCreate", VIEW, 2, 0, 0), screens(p), show(p)
    keyboard(p, "SwkbdAppearInputForm", KEYS + 0x5000), keyboard(p, "SwkbdCalc", 1)
    state = [4]
    for _ in range(11):
        for _ in range(8):
            key_step(p, r, state, *parts)
        show(p, *(named("swkbd", name) for name in ("SwkbdDrawTV", "SwkbdDrawDRC")))
    pictures.append((f"keyboard-pictures-{seed}", p.image((PAGE, 0x1000)), 10**10))


def keyboard_words():
    """A learned word is offered and taken, and a password character stays readable for two seconds."""
    p = Program(size=SIZE)
    samples(p)
    p.put(0x11000, utf16("one pearl")).put(0x11100, utf16("pe")).put(0x11200, utf16("Hint text")).put(0x11300, utf16("Send it"))
    for i, (text, kind, password) in enumerate(((0x1000, 1, 0), (0x1100, 1, 0), (0, 1, 2), (0, 0, 1))):
        p.put(0x15000 + 0x100 * i, 1, 4, 0, 0, 0, 0, 0, KEYS + 0x1300, 0, 0x01000000).put(0x150C0 + 0x100 * i, kind, -1, KEYS + text if text else 0, KEYS + 0x1200, -1, password)
    draws = [named("swkbd", name) for name in ("SwkbdDrawTV", "SwkbdDrawDRC")]

    def opened(i):
        keyboard(p, "SwkbdDisappearInputForm"), keyboard(p, "SwkbdCalc", 0), keyboard(p, "SwkbdAppearInputForm", KEYS + 0x5000 + 0x100 * i), keyboard(p, "SwkbdCalc", 0)

    def push(*keys):
        for key in keys:
            p.poke(SAMPLES + 4, key), keyboard(p, "SwkbdCalc", INFO)
    keyboard(p, "SwkbdCreate", VIEW, 1, 0, 0), screens(p), show(p)
    opened(0), push(8), opened(1), key_status(p), keyboard(p, "SwkbdCalcSubThreadPredict"), key_status(p), push(4), show(p, *draws), push(0x100, 0x800, 0x8000), show(p, *draws), key_status(p)
    opened(2), show(p, *draws), keyboard(p, "SwkbdCalcSubThreadFont"), show(p, *draws), push(0x8000, 0x400, 0x8000), show(p, *draws), sleep(p, 3 * SECOND), show(p, *draws), key_status(p)
    opened(3), show(p, *draws), push(0x8000, 0x80), show(p, *draws), key_status(p)
    pictures.append(("keyboard-words", p.image((PAGE, 0x1000), (LOG, 0x4000)), 10**10))


def keyboard_faults():
    def make(p, area=1):
        r = random.Random(1)
        prepare_keys(p, r, [0])
        p.put(0x15000, 1, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, *[0] * 45).put(0x150C0, 1, -1, 0, 0, -1, 0, 0, 0)
        p.put(0x13800, KEYS + 0x3C00).put(0x13C00, 0, 0, 0, SLOTS[named("swkbd", "SwkbdIsSelectCursorActive")])
        keyboard(p, "SwkbdCreate", VIEW, area, 0, 0)

    memory, argument = "service_memory", "service_argument"
    for i, (offset, value, stop) in enumerate(((0x1C, HOLE, memory), (0x1C, KEYS + 1, memory), (0x1C, KEYS + 0x1D00, argument), (0xC8, HOLE, memory), (0xC8, 0xFFFFFFFE, memory), (0xCC, KEYS + 0x1D00, argument),
                                               (0xA8, HOLE, memory), (0xA8, KEYS + 2, memory), (0xA8, KEYS + 0x3C04, memory))):
        fault(f"keyboard-record-{i}", lambda p: (make(p), p.put(0x11D00, b"ab" * 200), p.poke(KEYS + 0x5000 + offset, value)), "swkbd", "SwkbdAppearInputForm", KEYS + 0x5000, stop=stop)
    # Records that are refused without a fault.
    for i, (offset, value) in enumerate(((4, 5), (8, 4), (0x10, 20), (0xC0, 2), (0xD0, -2), (0xD4, 3), (0xAC, 8), (0xB0, 9))):
        p = Program(size=SIZE)
        make(p), p.poke(KEYS + 0x5000 + offset, value), keyboard(p, "SwkbdAppearInputForm", KEYS + 0x5000), keyboard(p, "SwkbdAppearKeyboard", KEYS + 0x5000), key_status(p)
        done(f"keyboard-refused-{i}", p)

    def opened(p, *receiver):
        make(p)
        p.put(0x150A8, *(receiver or (KEYS + 0x3800, KEYS + 0x4000, 5, -1, -1, -1)))
        keyboard(p, "SwkbdAppearKeyboard", KEYS + 0x5000), keyboard(p, "SwkbdCalc", 1), p.poke(SAMPLES + 4, 0x8000)
    # The object, the table, the method and the buffer change behind an open keyboard.
    for i, (at, value, stop) in enumerate(((KEYS + 0x3800, KEYS + 0x3C10, argument), (KEYS + 0x3C0C, KEYS, memory), (KEYS + 0x3C0C, 0x01000010, memory), (KEYS + 0x3C0C, 0x02000002, memory))):
        fault(f"keyboard-event-{i}", lambda p: (opened(p), p.poke(at, value)), "swkbd", "SwkbdCalc", INFO, stop=stop)
    for i, (word, stop) in enumerate(((SAMPLES + 2, memory), (HOLE, memory))):
        fault(f"keyboard-sample-{i}", lambda p: (opened(p), p.poke(INFO, word)), "swkbd", "SwkbdCalc", INFO, stop=stop)
    for i, top in enumerate((KEYS + 0x3840, KEYS + 0x3C40, KEYS + 0x4040, 32, HOLE)):
        fault(f"keyboard-frame-{i}", lambda p: (opened(p), p.value(1, top)), "swkbd", "SwkbdCalc", INFO, stop=argument if i < 3 else memory)
    for i, (words, stop) in enumerate((((KEYS + 0x3800, 1, 0, -1, 0, 0), argument), ((HOLE, 0, 0, -1, 0, 0), memory), ((0, KEYS + 1, 4, -1, 0, 0), memory), ((0, PAGE, 4, -1, 0, 0), memory), ((0, HOLE, 4, -1, 0, 0), memory),
                                       ((KEYS + 0x3800, KEYS + 0x3802, 2, -1, 0, 0), argument), ((KEYS + 0x3800, KEYS + 0x3C0E, 2, -1, 0, 0), argument), ((0, KEYS + 0x1D00, 5, -1, 0, 0), argument), ((0, KEYS, 65537, -1, 0, 0), argument))):
        fault(f"keyboard-receiver-{i}", lambda p: (opened(p), p.put(0x11D00, b"ab" * 200), p.put(0x13700, *words)), "swkbd", "SwkbdSetReceiver", KEYS + 0x3700, stop=stop)
    for i, (name, *args) in enumerate((("SwkbdCreate", VIEW, 6, 0, 0), ("SwkbdCreate", HOLE, 1, 0, 0), ("SwkbdCreate", VIEW, 1, 0, HOLE), ("SwkbdCreate", PAGE, 1, 0, 0), ("SwkbdSetControllerRemo", 5), ("SwkbdInitLearnDic", HOLE),
                                       ("SwkbdInitLearnDic", KEYS + 2), ("SwkbdGetDrawStringInfo", PAGE), ("SwkbdGetKeyboardCondition", VIEW + 2), ("SwkbdIsDecideOkButton", PAGE), ("SwkbdIsDecideCancelButton", HOLE),
                                       ("SwkbdSetUserSoundObj", VIEW + 1), ("SwkbdSetInputFormString", 0), ("SwkbdSetInputFormString", KEYS + 0x1001), ("SwkbdSetReceiver", VIEW + 2), ("SwkbdAppearInputForm", HOLE))):
        fault(f"keyboard-call-{i}", make if name in ("SwkbdAppearInputForm", "SwkbdCreate") else opened, "swkbd", name, *args, stop=argument if args in ([VIEW, 6, 0, 0], [5]) else memory)
    # A released block takes the receiver and the other objects with it.
    for part in range(4):
        p = Program(size=SIZE)
        make(p)
        block = p.call("MEMAllocFromDefaultHeap", 0x40)
        places = [KEYS + 0x3800, KEYS + 0x3C00, KEYS + 0x4000]
        if part < 3:
            places[part] = block
        p.poke(places[0], places[1]).poke(places[1] + 12 if part != 1 else block + 12, 0)
        p.poke(KEYS + 0x50A8, places[0]).poke(KEYS + 0x50AC, places[2]).poke(KEYS + 0x50B0, 5).poke(KEYS + 0x50B4, -1).poke(places[2], 0)
        keyboard(p, "SwkbdSetUserSoundObj", block), keyboard(p, "SwkbdSetUserControllerEventObj", KEYS)
        keyboard(p, "SwkbdAppearKeyboard", KEYS + 0x5000), keyboard(p, "SwkbdCalc", 1), key_status(p), p.call("MEMFreeToDefaultHeap", block), key_status(p)
        p.poke(SAMPLES + 4, 0x8000), keyboard(p, "SwkbdCalc", INFO), key_status(p)
        done(f"keyboard-released-{part}", p)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--original", type=Path, required=True)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/wii-u")
    parser.add_argument("--only", default="")
    args = parser.parse_args()
    account(), tasks(), objects(), friends(), figures(), communities()
    for seed in range(500):
        random_accounts(seed)
    dialog_faults(), dialog_pictures()
    for seed in range(80):
        dialogs(seed)
    keyboard_faults(), keyboard_words()
    for seed in range(4):
        keyboard_pictures(seed)
    for seed in range(150):
        keyboards(seed)
    # The programs that draw have reports to compare too.
    cases += [(*c, "returned") for c in pictures]
    cases = [c for c in cases if args.only in c[0]]
    pictures = [c for c in pictures if args.only in c[0]]
    with ProcessPoolExecutor(4) as pool:
        waiting = [pool.submit(compare_picture, args.exe.resolve(), args.original.resolve(), *c) for c in pictures]
        same = all([w.result() for w in waiting])
    sys.exit(0 if compare(args.exe.resolve(), args.original.resolve(), cases) and same else 1)
