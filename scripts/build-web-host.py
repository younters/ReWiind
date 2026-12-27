#!/usr/bin/env python3
"""Build the browser's half of the Blood version once: everything of a web build but the game.

    python3 scripts/build-web-host.py OUT

`alchemii build --target web` links a game's objects to what is in OUT and copies the rest. OUT gets
    link.json            the arguments for wasm-ld, with the objects of blood/pkg/web beside it
    audio-stream.wasm    blood/pkg/web_audio
    graphics-bindings_bg.wasm    blood/pkg/webgpu_worker
    files/               the page's own files, from web
    shell/               the screens of a site: blood/pkg/web_screens with its JavaScript, letters and pointers

Needs the Blood toolchain (ALCHEMII_BLOOD), wasm-ld, a Clang for WebAssembly (BLOOD_CC; Homebrew's is found)
and Cargo for nod (crates/nod-ffi).
"""

import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
WASM = "wasm32-unknown-unknown"
LIBRARY = "libalchemii_nod_ffi.a"
# Stands for the folder of `link.json` in its arguments.
HERE = "{host}"

# Runs as the linker of the Blood compiler: keeps the inputs and the arguments, and then links as usual,
# with the game missing.
KEEPER = """#!{python}
import json, shlex, shutil, subprocess, sys
from pathlib import Path
out, words, kept = Path({out!r}), [], []
for word in sys.argv[1:]:
    words += shlex.split(Path(word[1:]).read_text()) if word.startswith("@") else [word]
skip = False
for at, word in enumerate(words):
    if skip:
        skip = False
    elif word == "-o":
        skip = True
    elif word.startswith("--export=pprt_") or word.startswith("--export=alchemii_web_"):
        pass
    elif word.startswith("--thinlto-cache-dir="):  # a folder of this build alone
        pass
    elif not word.startswith("-") and Path(word).is_file():
        name = f"{{len(kept)}}-{{Path(word).name}}"
        shutil.copy(word, out / name)
        kept.append({here!r} + "/" + name)
    else:
        kept.append(word)
(out / "link.json").write_text(json.dumps(kept, indent=1) + "\\n")
sys.exit(subprocess.run([{linker!r}, *words, "--allow-undefined"]).returncode)
"""


def run(*command, **options):
    subprocess.run([str(part) for part in command], check=True, **options)


def blood(work, *arguments, **env):
    compiler = os.environ.get("ALCHEMII_BLOOD", "blood")
    # Two builds that share a store cancel each other.
    run(compiler, "--db", work / "store", "build", *arguments, cwd=ROOT / "blood", env=os.environ | env)


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    out = Path(sys.argv[1]).absolute()
    linker = shutil.which("wasm-ld") or sys.exit("wasm-ld is missing")
    run("cargo", "build", "-j", "4", "--release", "-p", "alchemii-nod-ffi", "--target", WASM, cwd=ROOT)
    TARGET.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=TARGET) as work:
        work = Path(work)
        made = work / "host"
        made.mkdir()
        keeper = work / "wasm-ld"
        keeper.write_text(KEEPER.format(python=sys.executable, out=str(made), here=HERE, linker=linker))
        keeper.chmod(0o755)
        # Apple's has no WebAssembly.
        clang = os.environ.get("BLOOD_CC", "/opt/homebrew/opt/llvm/bin/clang" if sys.platform == "darwin" else "clang")
        module = ("--target", WASM, "--emit", "cdylib", "--release")
        blood(work, "web.abi", *module, "-o", work / "web.wasm", BLOOD_WASM_LD=str(keeper), BLOOD_CC=clang)
        shutil.copy(TARGET / WASM / "release" / LIBRARY, made)
        words = json.loads((made / "link.json").read_text())
        words += [f"{HERE}/{LIBRARY}", "-z", "stack-size=1048576", "--strip-debug"]
        (made / "link.json").write_text(json.dumps(words, indent=1) + "\n")
        for name, file in [("web_audio", "audio-stream.wasm"), ("webgpu_worker.abi", "graphics-bindings_bg.wasm")]:
            blood(work, name, *module, "-o", made / file, BLOOD_WASM_LD=linker, BLOOD_CC=clang)
        shell = made / "shell"
        shell.mkdir()
        # The screens go deeper than the linker's 64 KiB of stack.
        deep = work / "wasm-ld-deep"
        deep.write_text(f'#!/bin/sh\nexec {shlex.quote(linker)} "$@" -z stack-size=1048576 --strip-debug\n')
        deep.chmod(0o755)
        blood(work, "web_screens.main", *module, "-o", shell / "app_bg.wasm", BLOOD_WASM_LD=str(deep), BLOOD_CC=clang)
        art = ROOT / "blood/pkg/screens/art"
        for file in (ROOT / "blood/pkg/web_screens/app.js", ROOT / "web/webgpu-imports.mjs", ROOT / "blood/pkg/letters/font/Inter-Medium.ttf",
                     ROOT / "blood/pkg/letters/font/Inter-LICENSE.txt", art / "pointer.png", art / "pressed.png", art / "select-lifted.png"):
            shutil.copy(file, shell)
        files = made / "files"
        files.mkdir()
        page = ROOT / "web"
        for file in sorted(page.iterdir()):
            if file.suffix in {".js", ".mjs", ".html"}:
                shutil.copy(file, files / file.name)
        if out.exists():
            if not (out / "link.json").is_file():
                sys.exit(f"{out} is there and is not a web host")
            shutil.rmtree(out)
        out.parent.mkdir(parents=True, exist_ok=True)
        shutil.move(made, out)
    print(out)


main()
