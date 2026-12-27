#!/usr/bin/env python3
"""Builds the bridge to IOBluetooth (spec 03f section 2) that the Blood program `alchemii` links on macOS.

usage: scripts/build-bluetooth.py

blood/pkg/program/macos.m becomes blood/pkg/program/lib/libalchemii_bluetooth.a, which git
ignores like the other libraries.
"""

import pathlib
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
SOURCE = ROOT / "blood/pkg/program/macos.m"
LIBRARY = ROOT / "blood/pkg/program/lib/libalchemii_bluetooth.a"


def main() -> None:
    if sys.platform != "darwin":
        sys.exit("the Bluetooth bridge is for macOS")
    LIBRARY.parent.mkdir(exist_ok=True)
    LIBRARY.unlink(missing_ok=True)
    tools = ["xcrun", "--sdk", "macosx"]
    with tempfile.TemporaryDirectory() as work:
        made = pathlib.Path(work) / "bluetooth.o"
        subprocess.run([*tools, "clang", "-O2", "-fobjc-arc", "-Werror", "-mmacosx-version-min=13.0",
                        "-c", str(SOURCE), "-o", str(made)], check=True)
        subprocess.run([*tools, "ar", "rcs", str(LIBRARY), str(made)], check=True)
    print(LIBRARY)


if __name__ == "__main__":
    main()
