#!/usr/bin/env python3
"""Make a per-user Windows installer from a ReWiind x64 release ZIP."""

import argparse
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory
import zipfile


HERE = Path(__file__).resolve().parent
BRAND = HERE.parents[1] / "docs/brand"
REQUIRED = {
    "ReWiind.exe", "SDL3.dll", "Licenses/LICENSE", "Licenses/LICENSE-SDL3.txt",
    "toolchain/LICENSE.TXT", "toolchain/bin/clang.exe", "toolchain/bin/ld.lld.exe",
}


def unpack(archive, work):
    """Write the same files as the ZIP and a list of the files Setup owns."""
    files = set()
    directories = set()
    seen = set()
    size = 0
    with zipfile.ZipFile(archive) as release:
        for item in release.infolist():
            if item.is_dir():
                continue
            root, _, name = item.filename.partition("/")
            parts = name.split("/")
            # Paths also become quoted literals in the NSIS removal script.
            if (root != archive.stem or name.casefold() in seen
                    or any(not re.fullmatch(r"[\w+-][\w+.-]*", part, re.ASCII) or part.endswith(".")
                           for part in parts)
                    or (name not in {"ReWiind.exe", "SDL3.dll"} and parts[0] not in {"Licenses", "toolchain"})):
                raise ValueError(f"Unexpected package entry: {item.filename}")
            seen.add(name.casefold())
            files.add(name)
            directories.update("/".join(parts[:i]) for i in range(1, len(parts)))
            dest = work / "payload" / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            with release.open(item) as src, dest.open("xb") as out:
                shutil.copyfileobj(src, out)
            size += item.file_size
    missing = REQUIRED - files
    if missing:
        raise ValueError("Missing from the Windows package: " + ", ".join(sorted(missing)))

    # Use the same list for upgrade, rollback and uninstall. Players can keep
    # other files alongside the program, including in a subdirectory.
    with (work / "files.nsh").open("w", encoding="ascii") as manifest:
        for macro, paths in (("Files", sorted(files)), ("Directories", sorted(directories, reverse=True))):
            print(f"!macro {macro} action", file=manifest)
            for name in paths:
                path = name.replace("/", "\\")
                print(f'  !insertmacro ${{action}} "{path}"', file=manifest)
            print("!macroend", file=manifest)
    return (size + 1023) // 1024


def build(archive):
    match = re.fullmatch(r"ReWiind-([0-9]+\.[0-9]+\.[0-9]+)-windows-x86_64\.zip", archive.name)
    if not match:
        raise ValueError("Expected ReWiind-VERSION-windows-x86_64.zip")
    if not shutil.which("makensis"):
        raise ValueError("Install NSIS 3 first (brew install makensis on macOS).")
    setup = archive.with_name(archive.stem + "-setup.exe")
    with TemporaryDirectory(dir=archive.parent) as tmp:
        work = Path(tmp)
        size = unpack(archive, work)
        shutil.copyfile(BRAND / "ReWiind.ico", work / "ReWiind.ico")
        shutil.copyfile(BRAND / "setup.bmp", work / "setup.bmp")
        shutil.copyfile(HERE / "setup.nsi", work / "setup.nsi")
        subprocess.run(["makensis", "-V2", "-WX", f"-DVERSION={match[1]}", f"-DSIZE_KIB={size}",
                        "setup.nsi"], cwd=work, check=True)
        result = work / setup.name
        with result.open("rb") as f:
            digest = hashlib.file_digest(f, "sha256").hexdigest()
        checksum = work / (setup.name + ".sha256")
        checksum.write_text(f"{digest}  {setup.name}\n", encoding="ascii")
        print(result.replace(setup))
        print(checksum.replace(archive.parent / checksum.name))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    try:
        build(parser.parse_args().archive.resolve())
    except (OSError, ValueError, zipfile.BadZipFile, subprocess.CalledProcessError) as error:
        parser.error(str(error))
