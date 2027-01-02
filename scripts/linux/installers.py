#!/usr/bin/env python3
"""Build native Linux installers from a locally packaged ReWiind archive."""

import argparse
import hashlib
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent


def debian(work, cpu, version, revision):
    arch = {"aarch64": "arm64", "x86_64": "amd64"}[cpu]
    package = work / f"rewiind_{version}-{revision}_{arch}.deb"
    tree = work / "deb"
    shutil.copytree(work / "stage", tree)
    (tree / "DEBIAN").mkdir()
    # Debian policy puts the complete license in the package's documentation.
    doc = tree / "usr/share/doc/rewiind"
    doc.mkdir(parents=True)
    shutil.copy(tree / "usr/share/licenses/rewiind/LICENSE", doc / "copyright")
    # On ARM64 ReWiind compiles and links games itself. Clang only takes the rare function that it can't.
    required, recommended = ("", "clang, lld, ") if arch == "arm64" else ("clang, lld, ", "")
    (tree / "DEBIAN/control").write_text(f"""Package: rewiind
Version: {version}-{revision}
Architecture: {arch}
Section: games
Priority: optional
Maintainer: younters <8783993+younters@users.noreply.github.com>
Homepage: https://github.com/younters/ReWiind
Depends: libc6 (>= 2.38), libgcc-s1, libstdc++6, {required}curl, ca-certificates, xdg-utils, libgtk-3-0t64, libsdl3-0 (>= 3.2.10), libvulkan1, libwayland-client0, librsvg2-common, hicolor-icon-theme, libfontconfig1, libfreetype6, libharfbuzz0b, liblzma5, zlib1g
Recommends: {recommended}bluez
Description: GameCube and Wii recompiler
 ReWiind compiles games from your own disc images.
""", encoding="utf-8")
    subprocess.run(["dpkg-deb", "--root-owner-group", "--build", tree, package], check=True)
    return package


def arch_linux(work, cpu, version, revision):
    shutil.copy(HERE / "PKGBUILD", work)
    config = Path("/etc/makepkg.conf").read_text(encoding="utf-8")
    (work / "makepkg.conf").write_text(config + """
PKGEXT='.pkg.tar.zst'
PACKAGER='younters <8783993+younters@users.noreply.github.com>'
PKGDEST="$PWD"
BUILDDIR="$PWD"
""", encoding="utf-8")
    # makepkg runs without privileges, including in the container build.
    prefix = []
    if os.geteuid() == 0:
        import pwd
        user = pwd.getpwnam("nobody")
        os.chown(work, user.pw_uid, user.pw_gid)
        prefix = ["runuser", "-u", user.pw_name, "--"]
    subprocess.run([*prefix, "env", f"HOME={work}", f"REWIIND_VERSION={version}",
                    f"REWIIND_REVISION={revision}", "makepkg", "--config", "makepkg.conf",
                    "--nodeps", "--nocheck", "--noconfirm"], cwd=work, check=True)
    return work / f"rewiind-{version}-{revision}-{cpu}.pkg.tar.zst"


def rpm(work, cpu, version, revision):
    subprocess.run(["rpmbuild", "-bb", "--define", f"_topdir {work}", "--define", "_buildhost rewiind",
                    "--define", f"rw_version {version}", "--define", f"rw_revision {revision}",
                    "--target", cpu, HERE / "rewiind.spec"], check=True)
    return work / f"RPMS/{cpu}/rewiind-{version}-{revision}.{cpu}.rpm"


def main():
    # Container mounts sometimes use a permissive umask, including for DEBIAN/.
    os.umask(0o022)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path, help="Linux tar.gz created by scripts/package.py")
    parser.add_argument("--revision", type=int, default=1)
    builders = {"arch": arch_linux, "deb": debian, "rpm": rpm}
    parser.add_argument("--format", choices=builders, action="append", help="Repeat for multiple formats. Defaults to deb and rpm.")
    args = parser.parse_args()
    match = re.fullmatch(r"ReWiind-(\d+\.\d+\.\d+)-linux-(arm64|x86_64)\.tar\.gz", args.archive.name)
    if not match or args.revision < 1:
        parser.error("Expected a ReWiind Linux archive and a positive revision.")
    version, arch = match.groups()
    cpu = "aarch64" if arch == "arm64" else arch
    if sys.platform != "linux" or cpu != platform.machine():
        parser.error("Run on Linux with the same architecture as the archive.")
    for name in args.format or ("deb", "rpm"):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            with tarfile.open(args.archive) as src:
                src.extractall(work, filter="data")
            root = work / args.archive.name.removesuffix(".tar.gz")
            prefix = work / "stage/usr"
            prefix.mkdir(parents=True)
            for part in ("bin", "lib", "share"):
                (root / part).rename(prefix / part)
            licenses = prefix / "share/licenses/rewiind"
            licenses.parent.mkdir()
            (root / "Licenses").rename(licenses)
            for file in prefix.rglob("*"):
                file.chmod(0o755 if file.is_dir() or file == prefix / "bin/rewiind" else 0o644)
            package = builders[name](work, cpu, version, args.revision)
            out = args.archive.parent / package.name
            shutil.copyfile(package, out)
            checksum = hashlib.sha256(out.read_bytes()).hexdigest()
            out.with_name(out.name + ".sha256").write_text(f"{checksum}  {out.name}\n", encoding="ascii")
            print(out)


if __name__ == "__main__":
    main()
