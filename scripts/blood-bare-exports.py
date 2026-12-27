#!/usr/bin/env python3
"""Check the exports that `blood-exports.py` makes with `signal_safe: true`, in a built program (with `--symbols`).

    blood-bare-exports.py PROGRAM [program|player]

Blood calls such an entry without its guard, so a trap in it ends the program by a signal: without the message, and
without waiting for files that are still being written. Nothing that these entries can reach may trap or read a
thread variable. Only a null record would. Lists each that does, with the way there, and fails.
"""

import re
import subprocess
import sys
from collections import deque
from pathlib import Path

program, package = sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else "program"
source = (Path(__file__).resolve().parent.parent / f"blood/pkg/{package}/exports.blood").read_text()
bare = re.findall(r'@c_fn\("(\w+)", signal_safe: true\)', source)

mac = sys.platform == "darwin"
tool = ["xcrun", "llvm-objdump"] if mac else ["llvm-objdump"]
lines, name = {}, None
listing = subprocess.Popen([*tool, "-d", "--no-show-raw-insn", program], stdout=subprocess.PIPE, text=True)
for line in listing.stdout:
    if head := re.match(r"[0-9a-f]+ <(.*)>:$", line):
        name = head[1]
        lines[name] = []
    elif name and line.strip():
        lines[name].append(line)


def ways_out(name):
    """The functions that this one calls or jumps to, and its own traps in brackets."""
    out, code = set(), lines.get(name, [])
    # On Linux the linker fills up to the next function with zeros, which read as a trap where that is one word. It is none
    # if nothing gets there: the code before it ends, and no jump goes to it.
    if len(code) > 1 and re.search(r"\tudf\t#0x0\b", code[-1]) and re.search(r"\t(ret|b|br|brk)\b(?!\.)", code[-2]):
        if not any(f"0x{code[-1].split(':')[0].strip()} <" in line for line in code):
            code = code[:-1]
    # An export first looks whether the address of the record is null, which compiled code never passes.
    null = re.search(r"\tcbz\tx0, 0x([0-9a-f]+)", code[0]) if code and name.removeprefix("_") in bare else None
    if null and sum(f"0x{null[1]} " in line for line in code) > 1:
        null = None
    for at, line in enumerate(code):
        call = re.search(r"\t(brk|udf|ud2|bl|b|b\.\w+|cbn?z|tbn?z|blr|br|call\w*|j\w+)\b(?:.*<([^+>]*)>)?", line)
        if not call:
            continue
        if call[1] in ("brk", "udf", "ud2"):
            jumped = null and line.lstrip().startswith(null[1] + ":") and re.search(r"\t(ret|b)\b", code[at - 1])
            if not jumped:
                out.add(f"({call[1]})")
        elif call[2]:
            if call[2] != name:
                out.add(call[2])
        elif not re.search(r"<", line):
            out.add(f"({call[1]})")
    return out


plain = lambda symbol: re.sub(r"\$?_?[0-9a-f]{16,}.*", "", symbol).removeprefix("_blood$")
bad = 0
for export in bare:
    first = next((s for s in ("_" + export, export) if s in lines), None)
    if first is None:
        sys.exit(f"{program} has no {export}")
    seen, queue, found = {first: None}, deque([first]), {}
    while queue:
        at = queue.popleft()
        for to in ways_out(at):
            if to.startswith("(") or "__blood_trap" in to or "__blood_blame" in to:
                found.setdefault(to, at)
            elif to not in seen:
                seen[to] = at
                queue.append(to)
    if found:
        bad += 1
        print(export, "; ".join(f"{plain(to)} in {plain(at)}" for to, at in found.items()))
print(f"{len(bare)} bare exports, {bad} that may trap")
sys.exit(bad != 0)
