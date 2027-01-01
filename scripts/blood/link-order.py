#!/usr/bin/env python3
"""Writes blood/link-order.txt: the functions of the Blood program that games spend their time in, hottest first.

The linker places them next to each other (scripts/blood/blood-clang), so that the processor needs few pages of code at a time.

usage: scripts/blood/link-order.py PROFILE... [--out FILE]

Each profile is one game, and all count the same. Build the program with --symbols, and record a game with
    perf record -F 2500 -e cycles:u -o GAME.data rewiind play LIBRARY DISC --headless --renderer gpu --frames 2400 ...
"""

import argparse
import collections
import pathlib
import subprocess

ROOT = pathlib.Path(__file__).resolve().parents[2]
SHARE = 0.995


def hot(profile: str) -> collections.Counter:
    """Each function's share of the cycles that the program itself took."""
    fields = subprocess.run(["perf", "script", "--no-demangle", "-i", profile, "-F", "period,ip,sym,dso"],
                            capture_output=True, text=True, errors="replace", check=True).stdout
    cycles = collections.Counter()
    for line in fields.splitlines():
        period, _, rest = line.split(None, 2)
        name, _, place = rest.rpartition(" (")
        if name.startswith("[") or ".so" in place or place.startswith("["):
            continue
        cycles[name.strip()] += int(period)
    total = sum(cycles.values())
    if not total:
        raise SystemExit(f"{profile} has no function of the program: was it built with --symbols?")
    return collections.Counter({name: count / total for name, count in cycles.items()})


def main() -> None:
    arguments = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    arguments.add_argument("profile", nargs="+")
    arguments.add_argument("--out", type=pathlib.Path, default=ROOT / "blood/link-order.txt")
    given = arguments.parse_args()
    shares = collections.Counter()
    for profile in given.profile:
        shares.update(hot(profile))
    names, reached = [], 0.0
    for name, share in sorted(shares.items(), key=lambda pair: (-pair[1], pair[0])):
        if reached >= SHARE * len(given.profile):
            break
        names.append(name)
        reached += share
    given.out.write_text("".join(name + "\n" for name in names))
    print(f"{given.out}: {len(names)} functions")


if __name__ == "__main__":
    main()
