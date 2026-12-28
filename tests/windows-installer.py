#!/usr/bin/env python3
"""Check that Setup ships exactly the app, licenses and compiler in the Windows ZIP."""

import argparse
import hashlib
from pathlib import Path
import shutil
import subprocess
import tempfile
import zipfile


def check(archive, setup, extractor):
    with tempfile.TemporaryDirectory() as tmp, zipfile.ZipFile(archive) as portable:
        output = Path(tmp)
        subprocess.run([extractor, "x", "-y", f"-o{output}", str(setup)], check=True,
                       stdout=subprocess.DEVNULL)
        # 7-Zip gives NSIS variables generated folder names. Locate the real
        # payload by its executable, without depending on variable numbers.
        [app] = output.rglob("ReWiind.exe")
        folder = app.parent
        installed = {p.relative_to(folder).as_posix() for p in folder.rglob("*") if p.is_file()}
        expected = {"Uninstall.exe"}
        for entry in portable.infolist():
            if entry.is_dir():
                continue
            root, _, name = entry.filename.partition("/")
            if root != archive.stem or name not in installed or name in expected:
                raise SystemExit(f"Unexpected or missing file: {entry.filename}")
            expected.add(name)
            with portable.open(entry) as zipped, (folder / name).open("rb") as unpacked:
                if hashlib.file_digest(zipped, "sha256").digest() != hashlib.file_digest(unpacked, "sha256").digest():
                    raise SystemExit(f"Different contents: {name}")
        if installed != expected:
            raise SystemExit(f"Unexpected installer contents: {sorted(installed ^ expected)}")
        print(f"Matched all {len(expected) - 1} files in {archive.name} and found the uninstaller.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    args = parser.parse_args()
    tool = shutil.which("7zz") or shutil.which("7z")
    if not tool:
        parser.error("Install 7-Zip to inspect Setup without running it.")
    archive = args.archive.resolve()
    check(archive, archive.with_name(archive.stem + "-setup.exe"), tool)
