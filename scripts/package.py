#!/usr/bin/env python3
"""Stage one native desktop build for local testing. No network, signing account or upload step."""

import argparse
import hashlib
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BRAND = ROOT / "docs/brand"
IDENTIFIER = "io.github.younters.ReWiind"
OUTPUT = ROOT / "target/packages"


def copy(source, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    destination.chmod(0o644)
    return destination


def check_paths(path):
    if re.search(rb"(/Users/|/home/|[A-Za-z]:\\Users\\)[^/\\\x00\n]+[/\\]", path.read_bytes()):
        sys.exit(f"Local home directory embedded in {path.name}. Rebuild with path remapping.")


def architecture(path, system, *, library=False):
    """Read the target architecture from the executable header."""
    data = path.read_bytes()
    if system == "linux" and data.startswith(b"\x7fELF\x02\x01"):
        arch = {62: "x86_64", 183: "arm64"}.get(int.from_bytes(data[18:20], "little"))
        if arch and int.from_bytes(data[16:18], "little") in (2, 3):
            return arch
    if system == "macos" and data.startswith(b"\xcf\xfa\xed\xfe"):
        if data[4:8] == b"\x0c\x00\x00\x01" and int.from_bytes(data[12:16], "little") == 2:
            return "arm64"
    if system == "windows" and data.startswith(b"MZ"):
        at = int.from_bytes(data[60:64], "little")
        pe = data[at:at + 26]
        flags = int.from_bytes(pe[22:24], "little")
        if pe.startswith(b"PE\0\0") and pe[24:] == b"\x0b\x02" and flags & 2 and bool(flags & 0x2000) == library:
            arch = {0x8664: "x86_64", 0xAA64: "arm64"}.get(int.from_bytes(pe[4:6], "little"))
            if arch:
                return arch
    sys.exit(f"{path.name} is not a supported {system} {'library' if library else 'executable'}.")


def notices(folder):
    for name in ("LICENSE", "NOTICE.md", "blood/pkg/ppc/LICENSE-ppc750cl",
                 "blood/pkg/codegen/LICENSE-object", "blood/pkg/letters/font/Inter-LICENSE.txt"):
        copy(ROOT / name, folder / name)
    shader = (ROOT / "blood/pkg/shader/fsr1.blood").read_text(encoding="utf-8")
    heading, end = shader.index("// Copyright"), shader.index("// THE SOFTWARE.\n") + len("// THE SOFTWARE.\n")
    (folder / "LICENSE-FSR.txt").write_text(re.sub("^// ?", "", shader[heading:end], flags=re.M), encoding="utf-8")
    tls = list((Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "mbedtls").glob("mbedtls-mbedtls-*/LICENSE"))
    if len(tls) != 1:
        sys.exit("Expected one mbedTLS source license in the build directory. Check the TLS build.")
    copy(tls[0], folder / "LICENSE-mbedTLS.txt")


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def macos(folder, binary, sdl, version):
    app = folder / "ReWiind.app"
    contents = app / "Contents"
    resources = contents / "Resources"
    exe = copy(binary, contents / "MacOS/rewiind")
    exe.chmod(0o755)
    copy(BRAND / "ReWiind.icns", resources / "ReWiind.icns")
    lib = copy(sdl, contents / "Frameworks/libSDL3.0.dylib")
    # The linker records paths to Rust archives in the debug symbol table.
    subprocess.run(["strip", "-S", exe], check=True)
    deps = [line.strip().split(" (compatibility")[0] for line in output("otool", "-L", exe).splitlines()[1:]]
    names = [name for name in deps if Path(name).name.startswith("libSDL3")]
    if len(names) != 1:
        sys.exit("Expected exactly one SDL3 dependency in the macOS build.")
    target = "@executable_path/../Frameworks/" + lib.name
    subprocess.run(["install_name_tool", "-change", names[0], target, exe], check=True)
    subprocess.run(["install_name_tool", "-id", "@rpath/" + lib.name, lib], check=True)
    for item in (exe, lib):
        for line in output("otool", "-L", item).splitlines()[1:]:
            if not line.strip().startswith(("/System/", "/usr/lib/", target, "@rpath/" + lib.name)):
                sys.exit(f"Unbundled dependency in {item.name}: {line.strip()}")

    def minimum(item):
        match = re.search(r"\bminos\s+([0-9.]+)", output("vtool", "-arch", "arm64", "-show-build", item))
        if not match:
            sys.exit(f"Missing macOS deployment target in {item.name}.")
        return tuple(map(int, match[1].split(".")))

    info = {
        "CFBundleExecutable": exe.name, "CFBundleIdentifier": IDENTIFIER, "CFBundlePackageType": "APPL",
        "CFBundleName": "ReWiind", "CFBundleDisplayName": "ReWiind", "CFBundleIconFile": "ReWiind.icns",
        "CFBundleShortVersionString": version, "CFBundleVersion": version, "NSHighResolutionCapable": True,
        "LSMinimumSystemVersion": ".".join(map(str, max(minimum(exe), minimum(lib)))),
        "NSBluetoothAlwaysUsageDescription": "ReWiind uses Bluetooth to connect Wii Remotes.",
        "NSLocalNetworkUsageDescription": "ReWiind uses your local network for phone and motion controllers.",
    }
    (contents / "Info.plist").write_bytes(plistlib.dumps(info))
    for item in (lib, app):
        subprocess.run(["codesign", "--force", "--sign", "-", "--timestamp=none", item], check=True)
    subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)


def linux(folder, binary):
    copy(binary, folder / "bin/rewiind").chmod(0o755)
    name = IDENTIFIER + ".desktop"
    copy(ROOT / "scripts/linux" / name, folder / "share/applications" / name)
    copy(BRAND / "app-icon.svg", folder / "share/icons/hicolor/scalable/apps" / (IDENTIFIER + ".svg"))


def windows(folder, binary, sdl, arch):
    if architecture(sdl, "windows", library=True) != arch:
        sys.exit("SDL3.dll and ReWiind.exe target different architectures.")
    copy(binary, folder / "ReWiind.exe")
    copy(sdl, folder / "SDL3.dll")
    copy(BRAND / "ReWiind.ico", folder / "ReWiind.ico")


def anonymous(info):
    if info.isdir():
        info.mode = 0o755
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    return info


def package(args):
    system = args.system
    binary = args.binary or ROOT / ("target/rewiind.exe" if system == "windows" else "target/rewiind")
    arch = architecture(binary, system)
    name = f"ReWiind-{args.version}-{system}-{arch}"
    OUTPUT.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=OUTPUT) as work:
        root = Path(work)
        folder = root / name
        notices(folder / "Licenses")
        if system != "linux":
            copy(args.sdl_license, folder / "Licenses/LICENSE-SDL3.txt")
        if system == "macos":
            macos(folder, binary, args.sdl, args.version)
        elif system == "windows":
            windows(folder, binary, args.sdl, arch)
        else:
            linux(folder, binary)
        for item in folder.rglob("*"):
            if item.is_file():
                check_paths(item)
        if system == "linux":
            archive = root / (name + ".tar.gz")
            with tarfile.open(archive, "w:gz") as tar:
                tar.add(folder, arcname=name, filter=anonymous)
        else:
            archive = root / (name + ".zip")
            with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as z:
                for file in sorted(folder.rglob("*")):
                    if file.is_file():
                        z.write(file, file.relative_to(root))
        checksum = archive.with_name(archive.name + ".sha256")
        checksum.write_text(f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}\n", encoding="ascii")
        for item in (archive, checksum):
            print(item.replace(OUTPUT / item.name))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("system", choices=["macos", "linux", "windows"])
    parser.add_argument("version", help="Numeric version, e.g. 0.1.0")
    parser.add_argument("--binary", type=Path, help="Defaults to target/rewiind or target/rewiind.exe")
    parser.add_argument("--sdl", type=Path, help="SDL3 dynamic library to bundle on macOS or Windows")
    parser.add_argument("--sdl-license", type=Path, help="License supplied with that exact copy of SDL3")
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", args.version):
        parser.error("Use a numeric version like 0.1.0.")
    if args.system == "macos" and sys.platform != "darwin":
        parser.error("Build the application bundle on macOS with the Xcode command line tools.")
    if args.system != "linux" and not (args.sdl and args.sdl_license):
        parser.error("Both --sdl and --sdl-license are required when bundling SDL3.")
    if args.system == "linux" and (args.sdl or args.sdl_license):
        parser.error("The Linux package uses system SDL3.")
    try:
        package(args)
    except (OSError, subprocess.CalledProcessError) as exc:
        sys.exit(str(exc))


if __name__ == "__main__":
    main()
