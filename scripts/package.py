#!/usr/bin/env python3
"""Package a desktop build or the reusable WebAssembly runtime without publishing it."""

import argparse
import hashlib
import json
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

from version import require

ROOT = Path(__file__).resolve().parents[1]
BRAND = ROOT / "docs/brand"
IDENTIFIER = "io.github.younters.ReWiind"
OUTPUT = ROOT / "target/packages"


def copy(source, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    destination.chmod(0o644)
    return destination


def check_paths(path, *, upstream_llvm=False):
    data = path.read_bytes()
    if upstream_llvm:
        # The checksum-pinned upstream libraries contain GitHub Actions build paths.
        data = data.replace(b"/home/runner/", b"/github-actions/")
    if re.search(rb"(/Users/|/home/|[A-Za-z]:\\Users\\)[^/\\\x00\n]+[/\\]", data):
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


def dependencies(folder, target):
    # Collect notices from the exact crate versions that Cargo linked.
    home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    command = ["cargo", "tree", "--locked", "--offline", "-p", "rewiind-nod-ffi",
               "--prefix", "none", "--edges", "normal", "--format", "{p}|{l}"]
    if target:
        command.extend(["--target", target])
    tree = subprocess.check_output(command, cwd=ROOT, text=True)
    entries = {}
    for line in tree.splitlines():
        package, terms = line.split("|", 1)
        name, version = package.split()[:2]
        if name != "rewiind-nod-ffi":
            entries[name, version[1:]] = terms.removesuffix(" (*)")
    embedded = {
        "bzip2-sys": ["bzip2-*/LICENSE"],
        "liblzma-sys": ["xz/COPYING", "xz/COPYING.0BSD"],
        "libz-sys": ["src/zlib/LICENSE"],
        "zstd-sys": ["zstd/LICENSE"],
    }
    with (folder / "Rust-dependencies.txt").open("w", encoding="utf-8") as out:
        for (name, version), terms in sorted(entries.items()):
            candidates = list((home / "registry/src").glob(f"*/{name}-{version}"))
            if not candidates:
                sys.exit(f"Missing Cargo source for {name} {version}. Build the disc reader first.")
            source = candidates[0]
            files = [file for file in source.iterdir() if file.is_file() and
                     file.name.lower().startswith(("license", "licence", "copying", "notice"))]
            # The published nod crate refers to the license at the workspace root.
            if name == "nod" and version == "2.0.0-alpha.9":
                files.append(ROOT / "crates/nod-ffi/LICENSE-nod")
            if not files:
                sys.exit(f"Missing license for {name} {version}.")
            for pattern in embedded.get(name, []):
                extra = list(source.glob(pattern))
                if not extra:
                    sys.exit(f"Missing {pattern} in {name} {version}.")
                files.extend(extra)
            print(f"{name} {version} ({terms})\nhttps://crates.io/crates/{name}/{version}", file=out)
            for file in sorted(files):
                print("\n" + file.read_text(encoding="utf-8").strip(), file=out)
            print("\n" + "-" * 72 + "\n", file=out)


def notices(folder, system, arch):
    for name in ("LICENSE", "NOTICE.md", "blood/pkg/ppc/LICENSE-ppc750cl",
                 "blood/pkg/codegen/LICENSE-object", "blood/pkg/letters/font/Inter-LICENSE.txt"):
        copy(ROOT / name, folder / name)
    shader = (ROOT / "blood/pkg/shader/fsr1.blood").read_text(encoding="utf-8")
    heading, end = shader.index("// Copyright"), shader.index("// THE SOFTWARE.\n") + len("// THE SOFTWARE.\n")
    (folder / "LICENSE-FSR.txt").write_text(re.sub("^// ?", "", shader[heading:end], flags=re.M), encoding="utf-8")
    compiler = shutil.which(os.environ.get("REWIIND_BLOOD", "blood"))
    if not compiler:
        sys.exit("Install Blood or set REWIIND_BLOOD to locate its runtime notices.")
    for name in ("LICENSE", "UNICODE-LICENSE.txt", "THIRD-PARTY-NOTICES.md"):
        copy(Path(compiler).resolve().parent / name, folder / "Blood" / name)
    dependencies(folder, {"web": "wasm32-unknown-unknown", "windows": "x86_64-pc-windows-gnu" if arch == "x86_64" else "aarch64-pc-windows-msvc"}.get(system))
    if system == "web":
        return
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    for name, place in (("mbedTLS", "mbedtls/mbedtls-mbedtls-*/LICENSE"), ("libdatachannel", "peers/libdatachannel-*/LICENSE"),
                        ("libjuice", "peers/libjuice-*/LICENSE"), ("plog", "peers/plog-*/LICENSE"), ("usrsctp", "peers/usrsctp-*/LICENSE.md")):
        found = list(target.glob(place))
        if len(found) != 1:
            sys.exit(f"Expected one {name} source license in the build directory. Check scripts/libraries/peers.py.")
        copy(found[0], folder / f"LICENSE-{name}.txt")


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
    subprocess.run(["codesign", "--force", "--sign", "-", "--timestamp=none", lib], check=True)


def macos_dmg(folder, archive):
    """Keep the notices with the app when it is dragged to Applications."""
    try:
        from dmgbuild import build_dmg
    except ImportError:
        sys.exit("Install dmgbuild in your packaging environment. See docs/packaging.md.")
    app = folder / "ReWiind.app"
    resources = app / "Contents/Resources"
    (folder / "Licenses").rename(resources / "Licenses")
    subprocess.run(["codesign", "--force", "--sign", "-", "--timestamp=none", app], check=True)
    subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)

    # Finder measures icon positions in points. dmgbuild combines both scales.
    background = folder / "install.png"
    for width, suffix in ((576, ""), (1152, "@2x")):
        output("sips", "-s", "format", "png", "-Z", str(width), ROOT / "scripts/macos/install.svg",
               "--out", folder / f"install{suffix}.png")
    build_dmg(str(archive), "ReWiind", settings={
        "files": [str(app)],
        "symlinks": {"Applications": "/Applications"},
        "icon": str(resources / "ReWiind.icns"),
        "background": str(background),
        "window_rect": ((240, 180), (576, 288)),
        "icon_locations": {"ReWiind.app": (140, 130), "Applications": (436, 130)},
        "icon_size": 112,
        "text_size": 14,
    })
    subprocess.run(["hdiutil", "verify", "-quiet", archive], check=True)
    # Finder attributes added during imaging can invalidate an otherwise valid signature.
    mount = folder / "mounted"
    mount.mkdir()
    subprocess.run(["hdiutil", "attach", "-quiet", "-readonly", "-nobrowse", "-mountpoint", mount, archive], check=True)
    try:
        subprocess.run(["codesign", "--verify", "--deep", "--strict", mount / app.name], check=True)
        if (mount / "Applications").readlink() != Path("/Applications"):
            sys.exit("The disk image is missing the Applications shortcut.")
    finally:
        subprocess.run(["hdiutil", "detach", "-quiet", mount], check=True)


def linux(folder, binary):
    copy(binary, folder / "bin/rewiind").chmod(0o755)
    copy(ROOT / "scripts/linux/shared-radio.py", folder / "share/rewiind/shared-radio.py").chmod(0o644)
    rule = "70-rewiind-wii-remote.rules"
    copy(ROOT / "scripts/linux" / rule, folder / "lib/udev/rules.d" / rule)
    name = IDENTIFIER + ".desktop"
    copy(ROOT / "scripts/linux" / name, folder / "share/applications" / name)
    copy(BRAND / "app-icon.svg", folder / "share/icons/hicolor/scalable/apps" / (IDENTIFIER + ".svg"))
    copy(BRAND / "app-icon.png", folder / "share/icons/hicolor/1024x1024/apps" / (IDENTIFIER + ".png"))


def web(folder):
    """Resolve LLVM bitcode once. Ship a relocatable object with no local build paths."""
    source = ROOT / "target/web-host"
    host = folder / "web-host"
    host.mkdir()
    args = json.loads((source / "link.json").read_text(encoding="utf-8"))
    objects = [word for word in args if word.endswith(".o")]
    if not objects or any(not re.fullmatch(r"\{host\}/[\w.-]+\.o", word) for word in objects):
        sys.exit("Expected WebAssembly object files from scripts/web/build-host.py.")
    flags = [word for word in args if word.startswith(("--mllvm=", "--lto-", "-O"))]
    subprocess.run(["wasm-ld", "-r", "--strip-debug", *flags,
                    *(source / Path(word).name for word in objects), "-o", host / "runtime.o"], check=True)
    index = args.index(objects[0])
    args = [word for word in args if not word.endswith(".o")]
    args.insert(index, "{host}/runtime.o")
    (host / "link.json").write_text(json.dumps(args, indent=1) + "\n", encoding="utf-8")
    for name in ("librewiind_nod_ffi.a", "graphics-bindings_bg.wasm", "audio-stream.wasm"):
        copy(source / name, host / name)
    for name in ("app_bg.wasm", "app.js", "webgpu-imports.mjs", "Inter-Medium.ttf",
                 "Inter-LICENSE.txt", "pointer.png", "pressed.png", "select-lifted.png"):
        copy(source / "shell" / name, host / "shell" / name)
    for file in sorted((ROOT / "web").iterdir()):
        if file.suffix in {".js", ".mjs", ".html"}:
            copy(source / "files" / file.name, host / "files" / file.name)


def windows(folder, binary, sdl, arch, toolchain):
    from windows.dependencies import compiler_files

    if arch != "x86_64":
        sys.exit("The bundled game compiler targets Windows x64.")
    if architecture(sdl, "windows", library=True) != arch:
        sys.exit("SDL3.dll and ReWiind.exe target different architectures.")
    copy(binary, folder / "ReWiind.exe")
    copy(sdl, folder / "SDL3.dll")
    compiler_files(toolchain, folder / "toolchain")


def anonymous(info):
    if info.isdir():
        info.mode = 0o755
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    return info


def package(args):
    system = args.system
    binary = args.binary or ROOT / ("target/rewiind.exe" if system == "windows" else "target/rewiind")
    arch = "host" if system == "web" else architecture(binary, system)
    name = f"ReWiind-{args.version}-{system}-{arch}"
    OUTPUT.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=OUTPUT) as work:
        root = Path(work)
        folder = root / name
        notices(folder / "Licenses", system, arch)
        if system in {"macos", "windows"}:
            copy(args.sdl_license, folder / "Licenses/LICENSE-SDL3.txt")
        if system == "web":
            web(folder)
        elif system == "macos":
            macos(folder, binary, args.sdl, args.version)
        elif system == "windows":
            windows(folder, binary, args.sdl, arch, args.toolchain)
        else:
            linux(folder, binary)
        for item in folder.rglob("*"):
            if item.is_file():
                check_paths(item, upstream_llvm=system == "windows" and (folder / "toolchain") in item.parents)
        if system == "macos":
            archive = root / (name + ".dmg")
            macos_dmg(folder, archive)
        elif system == "linux":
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
    parser.add_argument("system", choices=["macos", "linux", "windows", "web"])
    parser.add_argument("version", help="Numeric version, e.g. 0.1.0")
    parser.add_argument("--binary", type=Path, help="Defaults to target/rewiind or target/rewiind.exe")
    parser.add_argument("--sdl", type=Path, help="SDL3 dynamic library to bundle on macOS or Windows")
    parser.add_argument("--sdl-license", type=Path, help="License supplied with that exact copy of SDL3")
    parser.add_argument("--toolchain", type=Path, help="Pinned LLVM-MinGW ZIP for Windows game builds")
    args = parser.parse_args()
    if (args.system == "windows") != bool(args.toolchain):
        parser.error("Only Windows packages require --toolchain.")
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", args.version):
        parser.error("Use a numeric version like 0.1.0.")
    require(args.version)
    if args.system == "macos" and sys.platform != "darwin":
        parser.error("Build the application bundle on macOS with the Xcode command line tools.")
    if args.system in {"macos", "windows"} and not (args.sdl and args.sdl_license):
        parser.error("Both --sdl and --sdl-license are required when bundling SDL3.")
    if args.system in {"linux", "web"} and (args.sdl or args.sdl_license):
        parser.error("Only macOS and Windows packages include SDL3.")
    if args.system == "web" and args.binary:
        parser.error("The web package uses target/web-host.")
    try:
        package(args)
    except (OSError, subprocess.CalledProcessError) as exc:
        sys.exit(str(exc))


if __name__ == "__main__":
    main()
