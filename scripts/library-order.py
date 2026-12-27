#!/usr/bin/env python3
"""library-order.py SAMPLES > ORDER: an order file for a game library's code from `perf script -F ip,sym,symoff` of a run.

A library built with ALCHEMII_CODE_ORDER=ORDER has the code that ran in the profile in one place in each of its objects,
functions next to those they call. The profile must be of a library that the same program built with the same switches
and without an order, since the file names places in it. ALCHEMII_FUNC_ORDER=ORDER uses
the same format, adding the samples per function and ordering whole functions across objects.
ALCHEMII_HOT_ORDER=ORDER uses those ranks to place hot fragments before rare fragments."""
import re, sys
from collections import Counter, defaultdict


def main():
    if len(sys.argv) != 2: sys.exit(__doc__)
    seen, other = defaultdict(Counter), 0
    with open(sys.argv[1], errors="replace") as lines:
        for line in lines:
            m = re.search(r"\s\"?(alchemii_[\w.]+)\"?\+0x([0-9a-f]+)", line)
            if m: seen[m[1]][int(m[2], 16) // 4] += 1
            elif line.strip(): other += 1
    for name, words in seen.items(): print(name, *(f"{w}-{w}:{n}" for w, n in sorted(words.items())))
    print(f"{sum(sum(w.values()) for w in seen.values())} samples in {len(seen)} functions; {other} lines elsewhere", file=sys.stderr)


if __name__ == "__main__": main()
