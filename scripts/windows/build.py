#!/usr/bin/env python3
"""Cross-compile the Windows x64 desktop from macOS using LLVM and MinGW-w64."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

from dependencies import COMPILER_SHA, COMPILER_URL, PLATFORM, download, sdl_files

ROOT = Path(__file__).resolve().parents[2]
sys.path.append(str(ROOT / "scripts"))
from version import of_program, require

TARGET = "x86_64-w64-windows-gnu"
RUST_TARGET = "x86_64-pc-windows-gnu"
NATIVE = (
    "program/calls", "program/map_ahead", "program/windows", "screens/art", "screens/names",
    "screens/chosen", "screens/remote_search", "machine/test_place", "machine/guest_ram", "real_remote/angles",
    "desktop/trapped", "desktop/networks_windows", "desktop/file_menu_windows", "desktop/remotes_windows", "jit/code_memory", "vulkan/bitmap_windows",
)
LIBRARIES = (
    "stdc++ ws2_32 user32 gdi32 kernel32 bcrypt crypt32 psapi dwrite dwmapi uxtheme synchronization "
    "ntdll advapi32 userenv ole32 shell32 comdlg32 comctl32 iphlpapi uuid winmm winpthread"
)


def run(*args, cwd=ROOT, env=None):
    subprocess.run(args, cwd=cwd, env=env, check=True)


def output(*args):
    return subprocess.check_output(args, text=True, cwd=ROOT).strip()


def brew(formula):
    return Path(output("brew", "--prefix", formula))


def compile_native(build, sdl, llvm, common):
    objects = []
    opts = [*common, "-Wall", "-D_WIN32_WINNT=0x0A00", "-DWINVER=0x0A00", "-c"]
    for unit in NATIVE:
        obj = build / (unit.replace("/", "_") + ".o")
        run(*opts, "-I", sdl / "include", "-std=c23", f"blood/pkg/{unit}.c", "-o", obj)
        objects.append(obj)
    run(*opts, "-std=c++23", "-fno-exceptions", "-fno-rtti", "blood/pkg/letters/letters_windows.cpp",
        "-o", build / "letters.o")
    own, _ = of_program()
    run(llvm / "llvm-windres", f"--target={TARGET}", f"-DVERSION={own}", f"-DVERSION_NUMBERS={own.replace('.', ',')}",
        "scripts/windows/rewiind.rc", "-o", build / "resource.o")
    return [*objects, build / "letters.o", build / "resource.o"]


def compile_blood(build, llvm, common, native, jobs):
    blood = shutil.which(os.environ.get("REWIIND_BLOOD", "blood"))
    if not blood or not output(blood, "--version").startswith("blood 0.0.20 "):
        raise SystemExit("Install Blood 0.0.20 or set REWIIND_BLOOD.")
    ir = build / "ir"
    run(blood, "pkg", "fetch", cwd=ROOT / "blood")
    # Blood emits Win64 calling conventions for this target. Clang targets
    # MinGW's CRT in the final objects so the build does not require MSVC.
    run(blood, "build", "rewiind.main.main", "--emit", "ir", "--target", "x86_64-pc-windows-msvc",
        "-o", ir, cwd=ROOT / "blood", env={**os.environ, "BLOOD_CPU": "generic"})

    def compile_one(path):
        obj = path.with_suffix(".bc")
        run(*common, "-Wno-override-module", "-flto=thin", "-c", path, "-o", obj)
        return obj

    with ThreadPoolExecutor(max_workers=jobs) as pool:
        shards = list(pool.map(compile_one, sorted(ir.glob("*.ll"))))
    # The IR contains platform-specific services, including macOS and
    # Linux-only imports. Drop unreachable paths before the COFF link.
    public = {"main", "blood_restore_abnormal_exit", "blood_restore_abnormal_exit_async",
              "__blood_default_blood_restore_abnormal_exit", "__blood_default_blood_restore_abnormal_exit_async"}
    symbols = output(llvm / "llvm-nm", "--undefined-only", *native)
    for line in symbols.splitlines():
        if " U rewiind_" in line:
            public.add(line.split()[-1])
    exports = build / "keep.txt"
    exports.write_text("\n".join(sorted(public)) + "\n", encoding="ascii")
    run(llvm / "llvm-link", *shards, "-o", build / "all.bc")
    run(llvm / "opt", "-passes=internalize,globaldce,globalopt,ipsccp,globaldce",
        f"-internalize-public-api-file={exports}", build / "all.bc", "-o", build / "app.bc")
    obj = build / "app.o"
    run(llvm / "llc", "-O=2", "-filetype=obj", "-function-sections", "-data-sections", "-o", obj, build / "app.bc")
    return obj


def build_windows(args, build):
    llvm = brew("llvm") / "bin"
    linker = brew("lld") / "bin/ld.lld"
    sysroot = brew("mingw-w64") / "toolchain-x86_64"
    sdl = sdl_files(args.cache, build)
    compiler = [llvm / "clang", f"--target={TARGET}", f"--sysroot={sysroot}"]
    common = [*compiler, "-O2", "-ffp-contract=off", "-ffile-compilation-dir=.", "-ffunction-sections", "-fdata-sections"]
    gcc_libs = Path(output(f"{PLATFORM}-gcc", "-print-libgcc-file-name")).parent
    env = {**os.environ, "CC_x86_64_pc_windows_gnu": f"{PLATFORM}-gcc",
           "CXX_x86_64_pc_windows_gnu": f"{PLATFORM}-g++", "AR_x86_64_pc_windows_gnu": f"{PLATFORM}-ar"}
    run(sys.executable, "scripts/libraries/nod.py", "--target-dir", args.target_dir, "--target", RUST_TARGET, env=env)
    peers = build / "librewiind_peers.a"
    tools = f"--target={TARGET} --sysroot={sysroot}"
    run(sys.executable, "scripts/libraries/peers.py", "--windows", "--output", peers, env={
        **os.environ, "CC": f"{llvm / 'clang'} {tools}", "CXX": f"{llvm / 'clang++'} {tools}", "AR": str(llvm / "llvm-ar"),
        "CARGO_TARGET_DIR": str(args.target_dir), "CARGO_BUILD_JOBS": str(args.jobs)})
    native = compile_native(build, sdl, llvm, common)
    blood = compile_blood(build, llvm, common, native, args.jobs)
    exe = args.target_dir / "rewiind.exe"
    run(*compiler, f"-L{gcc_libs}", f"-fuse-ld={linker}", "-static",
        "-Wl,--subsystem,windows,--gc-sections,--exclude-all-symbols,--stack,8388608,--no-insert-timestamp",
        blood, *native, peers, args.target_dir / RUST_TARGET / "release/librewiind_nod_ffi.a", sdl / "lib/libSDL3.dll.a",
        *(f"-l{lib}" for lib in LIBRARIES.split()), "-o", build / exe.name)
    run(llvm / "llvm-strip", "-o", exe, build / exe.name)
    shutil.copyfile(sdl / "bin/SDL3.dll", args.target_dir / "SDL3.dll")
    print(exe, flush=True)
    if args.package:
        toolchain = download(args.cache, COMPILER_URL, COMPILER_SHA)
        run(sys.executable, "scripts/package.py", "windows", args.package, "--binary", exe,
            "--sdl", args.target_dir / "SDL3.dll", "--sdl-license", sdl / "share/licenses/SDL3/LICENSE.txt",
            "--toolchain", toolchain)
        archive = ROOT / "target/packages" / f"ReWiind-{args.package}-windows-x86_64.zip"
        run(sys.executable, "scripts/windows/installer.py", archive)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", metavar="VERSION", help="Also make the Windows installer and portable ZIP.")
    parser.add_argument("--cache", type=Path, default=ROOT / "target/windows/downloads")
    parser.add_argument("--target-dir", type=Path, default=ROOT / "target")
    parser.add_argument("--jobs", type=int, default=min(os.cpu_count() or 1, 4))
    args = parser.parse_args()
    args.cache = args.cache.resolve()
    args.target_dir = args.target_dir.resolve()
    args.target_dir.mkdir(parents=True, exist_ok=True)
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    if args.package:
        require(args.package)
    with TemporaryDirectory(prefix="win64-", dir=args.target_dir) as tmp:
        build_windows(args, Path(tmp))


if __name__ == "__main__":
    main()
