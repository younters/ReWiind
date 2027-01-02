#!/usr/bin/env python3
"""Build the browser's half of the Blood version once: everything of a web build but the game.

    python3 scripts/web/build-host.py OUT

`rewiind build --target web` links a game's objects to what is in OUT and copies the rest. OUT gets
    link.json            the arguments for wasm-ld, with the objects of blood/pkg/web beside it
    audio-stream.wasm    blood/pkg/web_audio
    graphics-bindings_bg.wasm    blood/pkg/webgpu_worker
    files/               the page's own files, from web
    shell/               the screens of a site: blood/pkg/web_screens with its JavaScript, letters and pointers
    demo/                what a site needs to build games in the browser (docs/web-demo.md): the compiler,
                         blood/pkg/web_compiler, and the runtime linked alone, to which web/link-game.mjs adds a game

Needs the Blood toolchain (REWIIND_BLOOD), wasm-ld, a Clang for WebAssembly (BLOOD_CC; Homebrew's is found)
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

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

from libraries.nod import build_nod

TARGET = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
WASM = "wasm32-unknown-unknown"
LIBRARY = "librewiind_nod_ffi.a"
# Stands for the folder of `link.json` in its arguments.
HERE = "{host}"

# Runs as the linker of the Blood compiler: keeps the inputs and the arguments, and then links as usual,
# with the game missing.
KEEPER = """#!{python}
import json, shlex, shutil, subprocess, sys
from pathlib import Path
out, words, kept, asked = Path({out!r}), [], [], []
for word in sys.argv[1:]:
    words += shlex.split(Path(word[1:]).read_text()) if word.startswith("@") else [word]
skip = False
for at, word in enumerate(words):
    if skip:
        skip = False
    elif word == "-o":
        skip = True
    elif word.startswith("--export=pprt_") or word.startswith("--export=rewiind_web_"):
        asked.append(word)
    elif word.startswith("--thinlto-cache-dir="):  # a folder of this build alone
        pass
    elif not word.startswith("-") and Path(word).is_file():
        name = f"{{len(kept)}}-{{Path(word).name}}"
        shutil.copy(word, out / name)
        kept.append({here!r} + "/" + name)
    else:
        kept.append(word)
(out / "link.json").write_text(json.dumps(kept, indent=1) + "\\n")
(out / "exports.json").write_text(json.dumps(asked))
sys.exit(subprocess.run([{linker!r}, *words, "--allow-undefined"]).returncode)
"""

# The runtime alone has this in place of a game. web/link-game.mjs replaces the functions that name it.
NO_GAME = "__attribute__((used)) const unsigned char rewiind_game[8];\n"
STACK = 1 << 20
# Where the runtime's data begins when a game is added in the browser. The game's data goes between the stack and
# this. Memory that nothing writes costs nothing but addresses.
GAME_ROOM = 128 << 20
# What a game's objects and web/link-game.mjs name in the runtime, besides the functions that it exports for them.
FOR_THE_GAME = ["__stack_pointer", "rewiind_places_word", "rewiind_web_game", "rewiind_web_places", "rewiind_web_away",
                "rewiind_web_unbound"]


def run(*command, **options):
    subprocess.run([str(part) for part in command], check=True, **options)


def blood(work, *arguments, **env):
    compiler = os.environ.get("REWIIND_BLOOD", "blood")
    # Two builds that share a store cancel each other.
    run(compiler, "--db", work / "store", "build", *arguments, cwd=ROOT / "blood", env=os.environ | env)


def link_base(made, demo, linker, clang, work):
    """The runtime without a game, with room for one."""
    source = work / "no-game.c"
    source.write_text(NO_GAME)
    run(clang, f"--target={WASM}", "-c", source, "-o", work / "no-game.o")
    words = [word.replace(HERE, str(made)) for word in json.loads((made / "link.json").read_text())]
    asked = made / "exports.json"
    names = [word.partition("=")[2] for word in json.loads(asked.read_text())] + FOR_THE_GAME
    asked.unlink()
    run(linker, *words, work / "no-game.o", *(f"--export={name}" for name in dict.fromkeys(names)),
        "--stack-first", f"--global-base={GAME_ROOM}", "--strip-all", "--fatal-warnings", "-o", demo / "base.wasm")
    (demo / "base.json").write_text(json.dumps({"low": STACK, "high": GAME_ROOM}) + "\n")


def build_reader(clang):
    """Builds nod for the browser. Its RVZ reader times each read, but wasm32 has no clock and panics, so
    this builds a copy without that."""
    listed = subprocess.run(["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", WASM],
                            cwd=ROOT, check=True, stdout=subprocess.PIPE).stdout
    nod = next(Path(own["manifest_path"]).parent for own in json.loads(listed)["packages"] if own["name"] == "nod")
    # Always in the same place, so that Cargo keeps what it built.
    copy = TARGET / "web-reader"
    shutil.rmtree(copy, ignore_errors=True)
    copy.mkdir()
    shutil.copytree(ROOT / "crates", copy / "crates")
    shutil.copytree(nod, copy / "nod")
    shutil.copy(ROOT / "Cargo.lock", copy)
    (copy / "Cargo.toml").write_text((ROOT / "Cargo.toml").read_text() + '\n[patch.crates-io]\nnod = { path = "nod" }\n')
    source = copy / "nod/src/io/wia.rs"
    text = source.read_text()
    for old, new in [("let io_start = Instant::now();", ""), ("io_start.elapsed()", "std::time::Duration::ZERO"), ("    time::Instant,\n", "")]:
        if text.count(old) != 1:
            sys.exit(f"nod has changed: {old!r} is {text.count(old)} times in wia.rs")
        text = text.replace(old, new)
    source.write_text(text)
    # zstd-sys builds C objects too. On macOS the system archiver can
    # silently discard WebAssembly objects and leave an empty libzstd.a.
    compiler = shutil.which(clang)
    if not compiler:
        sys.exit(f"Could not find {clang}. Set BLOOD_CC to a Clang with WebAssembly support.")
    os.environ.setdefault("CC_wasm32_unknown_unknown", compiler)
    archiver = Path(compiler).resolve().with_name("llvm-ar")
    if archiver.is_file():
        os.environ.setdefault("AR_wasm32_unknown_unknown", str(archiver))
    # Only nod's own entry in the lock file changes.
    build_nod("-j", "4", "--target", WASM, "--target-dir", TARGET, root=copy, lock="--offline")


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    out = Path(sys.argv[1]).absolute()
    linker = shutil.which("wasm-ld") or sys.exit("wasm-ld is missing")
    TARGET.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=TARGET) as work:
        work = Path(work)
        clang = os.environ.get("BLOOD_CC", "/opt/homebrew/opt/llvm/bin/clang" if sys.platform == "darwin" else "clang")
        build_reader(clang)
        made = work / "host"
        made.mkdir()
        keeper = work / "wasm-ld"
        keeper.write_text(KEEPER.format(python=sys.executable, out=str(made), here=HERE, linker=linker))
        keeper.chmod(0o755)
        module = ("--target", WASM, "--emit", "cdylib", "--release")
        blood(work, "web.abi", *module, "-o", work / "web.wasm", BLOOD_WASM_LD=str(keeper), BLOOD_CC=clang)
        shutil.copy(TARGET / WASM / "release" / LIBRARY, made)
        words = json.loads((made / "link.json").read_text())
        words += [f"{HERE}/{LIBRARY}", "-z", f"stack-size={STACK}", "--strip-debug"]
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
        demo = made / "demo"
        demo.mkdir()
        link_base(made, demo, linker, clang, work)
        # The compiler reads the disc through nod too, and takes far more memory than the 16 pages that lld starts with.
        reader = work / "wasm-ld-reader"
        reader.write_text(f'#!/bin/sh\nexec {shlex.quote(linker)} "$@" {shlex.quote(str(made / LIBRARY))} -z stack-size=8388608 --strip-debug\n')
        reader.chmod(0o755)
        blood(work, "web_compiler.abi", *module, "-o", demo / "compiler.wasm", BLOOD_WASM_LD=str(reader), BLOOD_CC=clang)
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
