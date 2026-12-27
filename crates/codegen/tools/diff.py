"""Compares two objects made from the same Play shard: diff.py clang.o ours.o [runs] [function]."""
import os
import re
import subprocess
import sys

here = os.path.dirname(os.path.abspath(__file__))
a, b = sys.argv[1:3]
work = os.environ.get("DIFF_DIR", os.path.dirname(os.path.abspath(b)))


def names(obj, flag):
    out = subprocess.run(["nm", flag, obj], capture_output=True, text=True, check=True).stdout
    return [line.split()[-1] for line in out.splitlines()]


missing = sorted(set(names(a, "-u")) | set(names(b, "-u")))
skip = {"_memcpy", "_memset", "_bzero"}
missing = [m for m in missing if m not in skip]
ints = {}
ll = os.environ.get("DIFF_LL")
if ll:
    for m in re.finditer(r"^declare [^@]*@(\w+)\(([^)]*)\)", open(ll).read(), re.M):
        ints["_" + m[1]] = [t.split()[0] for t in m[2].split(",") if t.strip()]
with open(f"{work}/stubs.c", "w") as f:
    f.write("#include <stdint.h>\nuint64_t stub(int, uint64_t *);\n")
    table = []
    for i, m in enumerate(missing):
        kinds = ints.get(m, ["i64"] * 6)
        # Only the low half of an i32 means something.
        names_ = [f"{'uint32_t' if k in ('i32', 'i8', 'i16', 'i1') else 'uint64_t'} a{n}" for n, k in enumerate(kinds[:6]) if k not in ("double", "float", "<2")]
        count = len(names_)
        pick = ", ".join(n.split()[1] for n in names_) or "0"
        pointer = "pprt" not in m and "play_f" not in m
        if pointer and not re.match(r"_\w+\(", m) and m.endswith(("offsets", "targets")):
            f.write(f'uint64_t s{i}[1<<16] __asm__("{m}");\n')
        else:
            f.write(f'uint64_t s{i}({", ".join(names_) or "void"}) __asm__("{m}");\n')
            f.write(f'uint64_t s{i}({", ".join(names_) or "void"}) {{ uint64_t a[6] = {{{pick}}}; return stub({i}, a); }}\n')
        table.append((m, count))
    f.write("static const char *n[] = {" + ",".join(f'"{m}"' for m, _ in table) + ',""};\n')
    f.write("static int c[] = {" + ",".join(str(c) for _, c in table) + ",0};\n")
    f.write("const char *stub_name(int i) { return n[i]; }\nint stub_ints(int i) { return c[i]; }\n")
run = lambda *c: subprocess.run(c, check=True)
run("clang", "-O1", "-w", "-o", f"{work}/diff", f"{here}/diff.c", f"{work}/stubs.c", "-Wl,-export_dynamic")
for obj, lib in ((a, "liba.dylib"), (b, "libb.dylib")):
    # Two-level lookups keep each library's calls inside itself.
    run("clang", "-dynamiclib", "-w", "-o", f"{work}/{lib}", obj, "-undefined", "dynamic_lookup")
with open(f"{work}/names", "w") as f:
    f.write("\n".join(n[1:] for n in names(b, "-gjU") if n.startswith("_alchemii_play_f")))
sys.exit(subprocess.run([f"{work}/diff", f"{work}/liba.dylib", f"{work}/libb.dylib", f"{work}/names", *sys.argv[3:]]).returncode)
