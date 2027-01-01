#!/usr/bin/env python3
"""Puts the files of the phone's GamePad page into blood/pkg/server/lib, which git ignores.

blood/pkg/server/pages.c has them in the program itself, and a package only takes files of its own.
"""

import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parents[2]
PACKAGE = ROOT / "blood/pkg/server"


def main() -> None:
    names = re.findall(r'^#embed "lib/(.+)"$', (PACKAGE / "pages.c").read_text(encoding="utf-8"), re.M)
    (PACKAGE / "lib").mkdir(exist_ok=True)
    for name in names:
        made, data = PACKAGE / "lib" / name, (ROOT / "web" / name).read_bytes()
        if not made.is_file() or made.read_bytes() != data:
            made.write_bytes(data)


if __name__ == "__main__":
    main()
