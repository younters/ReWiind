#!/usr/bin/env python3
"""Write the functions that compiled code calls for `blood/pkg/player` and `blood/pkg/program` (the program `alchemii`),
and for the browser's module `blood/pkg/web`.

A program needs its own copy of `pkg/machine/abi.blood`, over its own host and renderer. This makes it,
with the list that hands the addresses to a game library, and `calls.c`. `--check` only tells whether all are current.
"""

import hashlib
import re
import sys
from pathlib import Path

PACKAGES = Path(__file__).resolve().parent.parent / "blood/pkg"
NOTE = "/// Made by scripts/blood-exports.py from pkg/machine/abi.blood. Change that file, not this one.\n"
BARE = ("// Not for signal handlers: `signal_safe` leaves out Blood's guard around the entry, which this needs not, as it\n"
        "// cannot trap. scripts/blood-check.sh checks that in the built program.\n")
ADDRESSES = ["alchemii_machine_address", "alchemii_machine_record_address"]
# Each program's package, its name in the symbols, its host and the key of its machine.
PROGRAMS = [("player", "player", "Watching(record.own.host)", "KEY"),
            ("program", "alchemii", "desktop.ConsoleOutlet(record.own.host)", "desktop.MACHINE")]

# How C declares the types of the exports.
C_TYPES = {"u32": "uint32_t ", "i32": "int32_t ", "u64": "uint64_t ", "machine.Record": "void *", "std.ffi.MutPtr<u64>": "uint64_t *"}
# Stores that games send to devices most of the time. The record alone does only those to the graphics port.
TO_DEVICES = ("store_slow", "psq_store")
ALWAYS_EXPANDED = """/// Always expanded, so that each export has only the code of its own operation. The browser's build
/// otherwise keeps one body that decides operation, precision and flags again at every call.
@inline(always)
fn compute("""
CALLS_NOTE = """// Made by scripts/blood-exports.py from pkg/machine/abi.blood. Change those, not this one.
//
// These functions first try the flat record alone, and only then take the machine out. A Blood function that can
// call C anywhere in it saves the arena in thread variables whenever it is called, and taking the machine out does.
// So both ways are functions of their own, and this file only chooses. It goes away once Blood can (README).
// The hash in a name is that of the signature on Blood's side, so
// files that do not belong together do not link.

#include <stddef.h>
#include <stdint.h>
#include <string.h>

// Where games see the registers of devices, but for the graphics port, whose blocks may wait in the record
// (specs/02a-registers.md). Only a guess at the way that will answer: both know all addresses.
static inline int is_device(uint32_t address) { return address >> 25 == 0xcc000000 >> 25 && address >> 5 != 0xcc008000 >> 5; }

"""


# Same lookup as Record.known_place and Record.known_dispatch. The cold fallback stays
# out of line so that saving registers for the Blood calls costs nothing on a hit.
DISPATCH = """#if UINTPTR_MAX == UINT64_MAX && (defined(__aarch64__) || defined(__x86_64__))
    unsigned char *bytes = record;
    uint32_t msr, dirty, tag, id;
    uint64_t context, key, hits;
    memcpy(&msr, bytes + DISPATCH_MSR, sizeof msr);
    memcpy(&dirty, bytes + DISPATCH_DIRTY, sizeof dirty);
    memcpy(&context, bytes + DISPATCH_CONTEXT, sizeof context);
    if (context == ((uint64_t)dirty << 32 | (msr & DISPATCH_MSR_MASK))) {
        memcpy(&tag, bytes + DISPATCH_TAG, sizeof tag);
        uint32_t slot = (target * (uint32_t)DISPATCH_HASH) >> (32 - ENTRY_BITS);
        const unsigned char *entry = bytes + DISPATCH_ENTRIES + slot * DISPATCH_ENTRY_SIZE;
        memcpy(&key, entry, sizeof key);
        if (key == ((uint64_t)tag << 32 | target)) {
            memcpy(&id, entry + DISPATCH_ENTRY_ID, sizeof id);
            memcpy(&hits, bytes + DISPATCH_HITS, sizeof hits);
            hits++;
            memcpy(bytes + DISPATCH_HITS, &hits, sizeof hits);
            return id > BOUNDARY ? id : 0;
        }
    }
#endif
    return dispatch_fallback(record, target);
}
"""


def split(body, program):
    """Splits the functions that first try the record alone, as `CALLS_NOTE` says: gives the new exports, the
    names that only C calls, and the C file."""
    results, inner, calls = set(), [], []

    def split_one(found):
        symbol, name, params, result, quick, rest = found.groups()
        if " return " not in quick:
            return found[0]
        params = params.strip()
        given = re.findall(r"(?:mut )?(\w+): ([^,]+)", params)
        declared = ", ".join(C_TYPES[kind] + item for item, kind in given)
        passed = ", ".join(item for item, _ in given)
        results.add(result)
        mark = hashlib.sha256(f"({params}) -> {result}, given: {result}, value: {result}".encode()).hexdigest()[:8]
        ways = [f"alchemii_{program}_{way}_{name}_{mark}" for way in ("quick", "slow")]
        inner.extend(ways)
        is_dispatch = name == "dispatch_next_id"
        prototypes = f"struct answer_{result} {ways[0]}({declared});\n{C_TYPES[result]}{ways[1]}({declared});\n"
        fallback = (f"    struct answer_{result} quick = {ways[0]}({passed});\n"
                    f"    return quick.given ? quick.value : {ways[1]}({passed});\n}}\n")
        signature = f"{C_TYPES[result]}{symbol}({declared}) {{\n"
        if is_dispatch:
            calls.append(prototypes
                         + f"static __attribute__((noinline)) uint32_t dispatch_fallback({declared}) {{\n"
                         + fallback + signature + DISPATCH)
        else:
            device = f"    if (is_device(address)) return {ways[1]}({passed});\n" if name in TO_DEVICES else ""
            calls.append(prototypes + signature + device + fallback)
        quick = re.sub(r"\breturn (\w+)", rf"return Answer_{result} {{ given: 1, value: \1 }}", quick)
        return (f'@c_fn("{ways[0]}")\npub fn quick_{name}({params}) -> Answer_{result} {{\n{quick}'
                f'    Answer_{result} {{ given: 0, value: 0 }}\n}}\n\n'
                f'@c_fn("{ways[1]}")\npub fn slow_{name}({params}) -> {result} {{\n{rest}}}\n')

    body = re.sub(r"(?ms)^@c_fn\(\"(\w+)\"\)\npub fn (\w+)\(([^)]*)\) -> (\w+) \{\n((?:(?!^\}).)*?)(^    provide \{ hw\.Outlet.*?)^\}\n",
                  split_one, body)
    answers = "".join(f"@repr(C)\n@derive(Copy)\npub struct Answer_{kind} {{ given: {kind}, value: {kind} }}\n\n" for kind in sorted(results))
    structs = "".join(f"struct answer_{kind} {{ {C_TYPES[kind]}given, value; }};\n"
                      f'_Static_assert(offsetof(struct answer_{kind}, value) == {int(kind[1:]) // 8}, "Answer_{kind} in exports.blood");\n'
                      for kind in sorted(results))
    dispatch = "\n".join((PACKAGES / "machine" / file).read_text() for file in ("probe.blood", "entry.blood"))
    constants = re.findall(r"const (DISPATCH_\w+|ENTRY_BITS|BOUNDARY): u32 = (0x[0-9a-f]+|[0-9]+)\n", dispatch)
    offsets = "".join(f"    {name} = {value},\n" for name, value in constants)
    return answers + body, inner, f"{CALLS_NOTE}{structs}\nenum {{\n{offsets}}};\n\n" + "\n".join(calls)


def write(package, program, host, key):
    """Writes one program's three files, and tells whether they were current."""
    source = (PACKAGES / "machine/abi.blood").read_text()
    start = source.index("// Compiled code's functions")
    body = source[start:source.index("// Running a machine.")]
    body = body.replace("hw.Outlet = hw.Nobody", f"hw.Outlet = {host}")
    body = re.sub(r"\bKEY\b", key, body)
    body = re.sub(r'@export\("alchemii_machine_(\w+)"\)', rf'@c_fn("alchemii_{program}_\1")', body)
    # A budget reads two thread variables a call. The machine's tests keep it; games call too often for that.
    body = re.sub(r"^@budget\(.*\)\n", "", body, flags=re.M)
    names = re.findall(rf'@c_fn\("alchemii_{program}_pprt_(\w+)"\)', body)
    helpers = re.findall(rf'@c_fn\("alchemii_{program}_jit_(\w+)"\)', body)
    body, inner, calls = split(body, program)
    # An export that works from the record alone needs neither the arena nor a guard for traps: its entry can be a bare
    # call. No signal handler calls it. `blood-bare-exports.py` checks that it reaches no trap. The float operations have some.
    body = re.sub(r'(?ms)^@c_fn\("(\w+)"\)\n((?:(?!^}|^@c_fn).)*)',
                  lambda f: f[0] if "provide {" in f[2] or "quietly(" in f[2] or "compute(" in f[2] or "counted(" in f[2] or "machine.float_" in f[2] or "block_float_op(" in f[2]
                  else f'{BARE}@c_fn("{f[1]}", signal_safe: true)\n{f[2]}', body)
    exports = f"{NOTE}namespace {package}\n\n{body.rstrip()}\n"

    lines = [NOTE, f"namespace {package}\n\n", "/// Naming a function here also keeps it in the program.\n",
             "shareable extern service Functions {\n"]
    for symbol in ADDRESSES:
        lines.append(f'    @c_symbol("{symbol}") fn {symbol}() -> std.ffi.CFn<u64>\n')
    lines.append(f'    @c_symbol("alchemii_{program}_unbound") fn unbound_region() -> std.ffi.CFn<u64>\n')
    lines += [f'    @c_symbol("alchemii_{program}_pprt_{name}") fn pprt_{name}() -> std.ffi.CFn<u64>\n' for name in names]
    lines += [f'    @c_symbol("alchemii_{program}_jit_{name}") fn jit_{name}() -> std.ffi.CFn<u64>\n' for name in helpers]
    lines += [f'    @c_symbol("{symbol}") fn {symbol}() -> std.ffi.CFn<u64>\n' for symbol in inner]
    lines.append("}\n\n")
    lines += ["/// The functions that blocks of the JIT call.\n", "fn helpers() -> jit.Helpers needs { Functions } {\n", "    jit.Helpers {\n"]
    lines += [f"        {name}: Functions.jit_{name}().raw()\n" for name in helpers]
    lines += ["    }\n", "}\n\n"]
    # One long function nests too deep for the compiler.
    parts = [names[at:at + 40] for at in range(0, len(names), 40)]
    for number, part in enumerate(parts):
        lines.append(f"priv fn add_part_{number}(mut all: std.Map<str, u64>) needs {{ Functions }} {{\n")
        lines += [f'    let _ = all.insert("pprt_{name}", Functions.pprt_{name}().raw())\n' for name in part]
        lines.append("}\n\n")
    lines += ["/// The functions by the names that game libraries use.\n",
              "fn functions() -> std.Map<str, u64> needs { Functions } {\n",
              "    let all: std.Map<str, u64> = std.Map.new()\n"]
    lines += [f"    let _ = Functions.{symbol}()\n" for symbol in ADDRESSES + inner]
    lines += [f"    add_part_{number}(mut all)\n" for number in range(len(parts))]
    lines += ["    all\n", "}\n"]

    current = True
    for name, text in [("exports.blood", exports), ("functions.blood", "".join(lines)), ("calls.c", calls)]:
        path = PACKAGES / package / name
        if path.exists() and path.read_text() == text:
            continue
        current = False
        if "--check" not in sys.argv:
            path.write_text(text)
    return current


def write_web():
    """Writes the exports of the browser's module, whose game is linked to them by name."""
    source = (PACKAGES / "machine/abi.blood").read_text()
    body = source[source.index("// Compiled code's functions"):source.index("// Running a machine.")]
    # Nothing there compiles blocks at run time.
    parts = re.split(r"(?m)^(?=(?:@budget.*\n)?@export)", body)
    body = "".join(part for part in parts if '@export("alchemii_machine_jit_' not in part)
    body = body.replace("hw.Outlet = hw.Nobody, gx.Answers = gx.AtOnce", "hw.Outlet = web.PageHost(record.own.host), gx.Answers = web.PageAnswers(record.own.host)")
    # The host calls the page, from a `provide` around its own.
    body = re.sub(r"(hw\.Outlet = web\.PageHost\(record\.own\.host\), [^{}]*?) \}", r"\1, web.Page }", body)
    body = re.sub(r"\bKEY\b", "web.KEY", body)
    body = body.replace('@export("alchemii_machine_unbound")', '@export("alchemii_web_unbound")')
    body = body.replace('@export("alchemii_machine_pprt_', '@export("pprt_')
    # A function is a number of 32 bits there.
    body = re.sub(r"\bfunction: u64\b", "function: u32", body)
    body = re.sub(r"(?<=, )function(?=\s*[,)])", "function.to_u64()", body)
    body = body.replace("@inline\nfn compute(", ALWAYS_EXPANDED)
    text = f"{NOTE}namespace web.abi\n\n{body.rstrip()}\n"
    path = PACKAGES / "web/exports.blood"
    if path.exists() and path.read_text() == text:
        return True
    if "--check" not in sys.argv:
        path.write_text(text)
    return False


def main():
    current = [write(*program) for program in PROGRAMS if (PACKAGES / program[0]).exists()] + [write_web()]
    if "--check" in sys.argv and not all(current):
        sys.exit("run scripts/blood-exports.py")


main()
