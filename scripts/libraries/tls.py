#!/usr/bin/env python3
"""Builds the TLS library of `rewiind serve --phone` (spec 06b) for the Blood program.

usage: scripts/libraries/tls.py [mbedtls-source-folder]

mbedTLS 3.6 LTS and the small C interface in blood/pkg/server/tls.c become
blood/pkg/server/lib/librewiind_tls.a, which git ignores like the other libraries. Without a folder
the pinned release is fetched once, and checked and unpacked anew each time, under CARGO_TARGET_DIR (or target).
"""

import hashlib
import os
import pathlib
import shutil
import subprocess
import sys
import tarfile
import urllib.request
from concurrent.futures import ThreadPoolExecutor

VERSION = "3.6.8"
DIGEST = "245c192db137c25224b02f72c06f77144d1f2f29823648a022e20fc159b45260"
URL = f"https://github.com/Mbed-TLS/mbedtls/archive/refs/tags/mbedtls-{VERSION}.tar.gz"
ROOT = pathlib.Path(__file__).resolve().parents[2]
PACKAGE = ROOT / "blood/pkg/server"


def fetch(work: pathlib.Path) -> pathlib.Path:
    return unpack(work, URL, DIGEST, f"mbedtls-mbedtls-{VERSION}", f"mbedtls-{VERSION}.tar.gz")


def unpack(work: pathlib.Path, url: str, digest: str, folder: str, name: str) -> pathlib.Path:
    """The folder of a pinned archive, which is fetched once."""
    source = work / folder
    archive = work / name
    if not archive.is_file():
        with urllib.request.urlopen(url) as reply:
            archive.write_bytes(reply.read())
    if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        archive.unlink()
        sys.exit(f"{name} is not the pinned archive")
    # An earlier folder may be cut short or changed.
    shutil.rmtree(source, ignore_errors=True)
    with tarfile.open(archive) as files:
        files.extractall(work, filter="data")
    return source


def main() -> None:
    work = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "mbedtls"
    work.mkdir(parents=True, exist_ok=True)
    source = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else fetch(work)
    objects = work / "objects"
    shutil.rmtree(objects, ignore_errors=True)
    objects.mkdir()
    compiler = os.environ.get("CC", "cc")
    flags = ["-O2", "-std=c99", "-fPIC", '-DMBEDTLS_USER_CONFIG_FILE="mbedtls_user_config.h"',
             f"-ffile-prefix-map={source}=mbedtls", f"-ffile-prefix-map={PACKAGE}=server",
             f"-I{source / 'include'}", f"-I{PACKAGE / 'tls'}"]
    if sys.platform == "darwin":
        flags.append("-mmacosx-version-min=13.0")

    def compile_one(path: pathlib.Path) -> str:
        made = objects / (path.stem + ".o")
        subprocess.run([compiler, *flags, "-c", str(path), "-o", str(made)], check=True)
        return str(made)

    sources = [*sorted((source / "library").glob("*.c")), PACKAGE / "tls/tls.c"]
    with ThreadPoolExecutor(int(os.environ.get("CARGO_BUILD_JOBS", "4"))) as pool:
        made = list(pool.map(compile_one, sources))
    library = PACKAGE / "lib/librewiind_tls.a"
    library.parent.mkdir(exist_ok=True)
    library.unlink(missing_ok=True)
    subprocess.run([os.environ.get("AR", "ar"), "rcs", str(library), *made], check=True)
    shutil.rmtree(objects)
    print(library)


if __name__ == "__main__":
    main()
