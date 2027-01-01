#!/bin/sh
# Build the desktop app from the repository root or any other directory.
set -eu
cd "$(dirname "$0")/.."
root=$PWD
blood=${REWIIND_BLOOD:-blood}
case "$blood" in
    /*) ;;
    */*) blood="$root/$blood" ;;
esac
command -v "$blood" >/dev/null || { echo 'Install Blood 0.0.20 or set REWIIND_BLOOD.' >&2; exit 1; }
case "$("$blood" --version)" in
    'blood 0.0.20 '*) ;;
    *) echo 'This workspace targets Blood 0.0.20.' >&2; exit 1 ;;
esac

case "$(uname -s)" in
    Darwin)
        export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-15.0}
        sdl=${SDL3_LIB:-"$(brew --prefix sdl3)/lib/libSDL3.dylib"}
        test -f "$sdl" || { echo 'Install SDL3 or set SDL3_LIB to libSDL3.dylib.' >&2; exit 1; }
        mkdir -p blood/pkg/program/lib
        cp -fL "$sdl" blood/pkg/program/lib/libSDL3.dylib
        python3 scripts/libraries/bluetooth.py
        ;;
    Linux) export BLOOD_CC="$root/scripts/blood/blood-clang" ;;
    *) echo 'The desktop build supports macOS and Linux.' >&2; exit 1 ;;
esac

(cd blood && "$blood" pkg fetch)
python3 scripts/libraries/nod.py --target-dir target
mkdir -p blood/pkg/program/lib
cp target/release/librewiind_nod_ffi.a blood/pkg/program/lib/
python3 scripts/libraries/tls.py
python3 scripts/libraries/pages.py
cd blood
"$blood" build rewiind.main.main --release --opt 3 --lto thin -o "$root/target/rewiind"
