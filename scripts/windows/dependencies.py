"""Pinned Windows dependencies. Keep the game compiler private to ReWiind."""

import hashlib
import shutil
import subprocess
import tarfile
import tempfile
import zipfile
from pathlib import Path

SDL = "3.4.18"
MINGW = "20261215"
PLATFORM = "x86_64-w64-mingw32"
COMPILER = f"llvm-mingw-{MINGW}-ucrt-x86_64"
SDL_URL = f"https://github.com/libsdl-org/SDL/releases/download/release-{SDL}/SDL3-devel-{SDL}-mingw.tar.gz"
SDL_SHA = "049b9dd711e3fb3f8d84feb998dfec54a75e17cf539c4a80ff4d058d839771cf"
COMPILER_URL = f"https://github.com/mstorsjo/llvm-mingw/releases/download/{MINGW}/{COMPILER}.zip"
COMPILER_SHA = "3a8a99a53ba23f48e8f9c41214e3170a97aeb1b0b7d9dd2eb4e2c514669a2797"


def download(cache, url, expected):
    cache.mkdir(parents=True, exist_ok=True)
    dest = cache / url.rsplit("/", 1)[-1]
    if not dest.exists():
        with tempfile.TemporaryDirectory(dir=cache) as tmp:
            part = Path(tmp) / dest.name
            subprocess.run(["curl", "-fLsS", "--retry", "3", "-o", part, url], check=True)
            verify(part, expected)
            part.replace(dest)
    else:
        verify(dest, expected)
    return dest


def verify(path, expected):
    with path.open("rb") as f:
        if hashlib.file_digest(f, "sha256").hexdigest() != expected:
            raise SystemExit(f"Unexpected SHA-256 for {path}. Remove it and retry.")


def sdl_files(cache, build):
    src = download(cache, SDL_URL, SDL_SHA)
    prefix = f"SDL3-{SDL}/{PLATFORM}/"
    with tarfile.open(src) as archive:
        files = [f for f in archive if f.name.startswith(prefix) and f.isfile()]
        archive.extractall(build, members=files, filter="data")
    return build / prefix


def compiler_files(src, folder):
    # Game modules arrive as LLVM IR. They only need the x64 driver,
    # linker, builtins and Windows runtime libraries, not a complete SDK.
    verify(src, COMPILER_SHA)
    files = {
        "bin": "clang.exe clang-23.exe ld.lld.exe libLLVM-23.dll libclang-cpp.dll libc++.dll libunwind.dll",
        f"{PLATFORM}/lib": (
            "dllcrt2.o crtbegin.o crtend.o libadvapi32.a libkernel32.a libmingw32.a libmoldname.a "
            "libmingwex.a libmsvcrt.a libm.a libuser32.a libshell32.a libucrt.a libunwind.a libunwind.dll.a"
        ),
        "lib/clang/23/lib/windows": "libclang_rt.builtins-x86_64.a",
        f"{PLATFORM}/share/mingw32": (
            "COPYING COPYING.MinGW-w64-runtime.txt COPYING.MinGW-w64.txt COPYING.winpthreads.txt "
            "COPYING.winstorecompat.txt"
        ),
        ".": "LICENSE.TXT",
    }
    with zipfile.ZipFile(src) as archive:
        for directory, names in files.items():
            (folder / directory).mkdir(parents=True, exist_ok=True)
            for name in names.split():
                relative = Path(directory) / name
                with archive.open(f"{COMPILER}/{relative.as_posix()}") as f, (folder / relative).open("wb") as dest:
                    shutil.copyfileobj(f, dest)
