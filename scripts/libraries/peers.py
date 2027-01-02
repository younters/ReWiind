#!/usr/bin/env python3
"""Builds the library that connects players who play together over the internet (blood/pkg/peers).

usage: scripts/libraries/peers.py [--windows] [--output FILE]

libdatachannel with its parts libjuice, usrsctp and plog, and the C interface in blood/pkg/peers/native/peers.cpp
become blood/pkg/peers/lib/librewiind_peers.a, which git ignores. It uses the mbedTLS of tls.py: run that first. A
copy stays beside it, for the linker. Windows has no other use for mbedTLS, so there it is a part of this library. The pinned
releases are fetched once, and checked and unpacked anew each time, under CARGO_TARGET_DIR (or target).
CC, CXX and AR choose the tools, with their options. `--windows` says that they build for Windows.
"""

import argparse
import os
import pathlib
import shlex
import shutil
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

import tls

ROOT = tls.ROOT
PACKAGE = ROOT / "blood/pkg/peers"
# libdatachannel 0.25.1, with the versions of its parts that it names itself.
PARTS = {
    "libdatachannel": ("paullouisageneau", "a4baabcb729bad013abf4770aa0863d17a014f4e",
                       "bd6135685876d297fd0fa01adcf20f1824f9d5a8302153bb0c9f29e6db06a84f"),
    "libjuice": ("paullouisageneau", "637a61398cd6461f9870dfefd0c21a6c545292e9",
                 "d3891fd38186c6bcc4e2a33ae160b0fa98106f3c6ebb01ce6971e778fe45681b"),
    "plog": ("SergiusTheBest", "94899e0b926ac1b0f4750bfbd495167b4a6ae9ef",
             "92a08bce559b5f28aa88d3fd9071567414b9f43a83fe2a05a6dd14f1da536072"),
    "usrsctp": ("paullouisageneau", "b80710d09ae9e5921d32fa23d1f9db22fa851c83",
                "aca2934d38e0b60150e7c76364ab974ffb7e7e69121ea9c3cb625c6c6aee4246"),
}
SOCKETS = {
    "darwin": ["__APPLE_USE_RFC_2292", "HAVE_SA_LEN", "HAVE_SIN_LEN", "HAVE_SIN6_LEN", "HAVE_SCONN_LEN",
               "HAVE_SYS_QUEUE_H", "HAVE_NETINET_IP_ICMP_H", "HAVE_NET_ROUTE_H", "HAVE_STDATOMIC_H"],
    "linux": ["_GNU_SOURCE", "HAVE_SYS_QUEUE_H", "HAVE_LINUX_IF_ADDR_H", "HAVE_LINUX_RTNETLINK_H",
              "HAVE_NETINET_IP_ICMP_H", "HAVE_NET_ROUTE_H", "HAVE_STDATOMIC_H"],
    "windows": [],
}


def unpack(work: pathlib.Path) -> dict[str, pathlib.Path]:
    return {name: tls.unpack(work, f"https://github.com/{owner}/{name}/archive/{commit}.tar.gz", digest,
                             f"{name}-{commit}", f"{name}-{commit}.tar.gz")
            for name, (owner, commit, digest) in PARTS.items()}


def commands(system: str, parts: dict[str, pathlib.Path], crypto: pathlib.Path) -> list[tuple[bool, pathlib.Path, list[str]]]:
    """For each source whether it is C++, and its options."""
    define = lambda *names: [f"-D{name}" for name in names]
    include = lambda *folders: [f"-I{folder}" for folder in folders]
    windows = define("WIN32_LEAN_AND_MEAN", "_WIN32_WINNT=0x0A00", "WINVER=0x0A00") if system == "windows" else []
    data, ice, sctp = parts["libdatachannel"], parts["libjuice"], parts["usrsctp"] / "usrsctplib"
    own = include(crypto / "include", tls.PACKAGE / "tls") + ['-DMBEDTLS_USER_CONFIG_FILE="mbedtls_user_config.h"']
    # usrsctp needs the `min` and `max` that the others must not have.
    channel = [*windows, "-DNOMINMAX", *own, *include(data / "include", data / "include/rtc", data / "src", ice / "include", sctp, parts["plog"] / "include"),
               *define("RTC_STATIC", "JUICE_STATIC", "RTC_ENABLE_WEBSOCKET=1", "RTC_ENABLE_MEDIA=0", "USE_NICE=0",
                       "RTC_SYSTEM_JUICE=0", "USE_MBEDTLS=1")]
    made = [(False, path, ["-std=c99", *own]) for path in (crypto / "library").glob("*.c")] if system == "windows" else []
    made += [(False, path, ["-std=gnu11", *windows, *include(ice / "include/juice", ice / "include"),
                            *define("USE_NETTLE=0", "NO_SERVER", "RELEASE=1", "JUICE_STATIC")])
             for path in (ice / "src").glob("*.c")]
    made += [(False, path, ["-std=gnu11", *windows, *include(sctp, sctp / "netinet"),
                            *define("__Userspace__", "SCTP_SIMPLE_ALLOCATOR", "SCTP_PROCESS_LEVEL_LOCKS", "INET", "INET6",
                                    *SOCKETS[system])]) for path in sctp.rglob("*.c")]
    made += [(True, path, ["-std=c++17", *channel]) for folder in ("src", "src/impl") for path in (data / folder).glob("*.cpp")]
    return [(plus, path, ["-w", *options]) for plus, path, options in sorted(made, key=lambda own: own[1])] + [
        (True, PACKAGE / "native/peers.cpp", ["-std=c++20", "-Wall", "-Wextra", "-Werror", *channel])]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--windows", action="store_true", help="the tools build for Windows")
    parser.add_argument("--output", type=pathlib.Path, default=PACKAGE / "lib/librewiind_peers.a")
    args = parser.parse_args()
    system = "windows" if args.windows else "darwin" if sys.platform == "darwin" else "linux"
    target = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    work, crypto = target / "peers", target / "mbedtls"
    for folder in (work, crypto):
        folder.mkdir(parents=True, exist_ok=True)
    shared = tls.PACKAGE / "lib/librewiind_tls.a"
    if system != "windows" and not shared.is_file():
        sys.exit("Run scripts/libraries/tls.py first.")
    parts, crypto = unpack(work), tls.fetch(crypto)
    objects = work / f"objects-{system}"
    shutil.rmtree(objects, ignore_errors=True)
    objects.mkdir()
    tools = [shlex.split(os.environ.get(name, usual)) for name, usual in (("CC", "cc"), ("CXX", "c++"))]
    common = ["-O2", "-ffunction-sections", "-fdata-sections", f"-ffile-prefix-map={work}=peers",
              f"-ffile-prefix-map={crypto}=mbedtls", f"-ffile-prefix-map={ROOT}=."]
    if system != "windows":
        common.append("-fPIC")
    if system == "darwin":
        common.append("-mmacosx-version-min=13.0")

    def compile_one(job: tuple[int, tuple[bool, pathlib.Path, list[str]]]) -> str:
        number, (plus, path, options) = job
        made = objects / f"{number}-{path.stem}.o"
        subprocess.run([*tools[plus], *common, *options, "-c", str(path), "-o", str(made)], check=True)
        return str(made)

    with ThreadPoolExecutor(int(os.environ.get("CARGO_BUILD_JOBS", "4"))) as pool:
        made = list(pool.map(compile_one, enumerate(commands(system, parts, crypto))))
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.unlink(missing_ok=True)
    subprocess.run([*shlex.split(os.environ.get("AR", "ar")), "rcs", str(args.output), *made], check=True)
    shutil.rmtree(objects)
    if system != "windows":
        shutil.copyfile(shared, args.output.with_name(shared.name))
    print(args.output)


if __name__ == "__main__":
    main()
