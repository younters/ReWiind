#!/usr/bin/env python3
"""Put together the site that builds games in the browser (docs/web-demo.md), for Cloudflare Pages.

    python3 scripts/web/build-demo.py WEB_HOST [OUT] [--no-samples]

WEB_HOST is what scripts/web/build-host.py made. OUT is web/demo/server/site if not given, and is replaced.
"""

import argparse
import hashlib
import json
import re
import shutil
import sys
from pathlib import Path

from samples import build_samples

ROOT = Path(__file__).resolve().parents[2]
LIMIT = 25 * 1024 * 1024  # a file of Cloudflare Pages
SECURITY = """  Cross-Origin-Opener-Policy: same-origin
  Cross-Origin-Embedder-Policy: require-corp
  Cross-Origin-Resource-Policy: same-origin
  X-Content-Type-Options: nosniff
  Referrer-Policy: no-referrer
  Content-Security-Policy: default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'
"""


def names(source, constant):
    """The files in a list of blood/pkg/commands/web.blood."""
    found = re.search(rf"const {constant}: \[str; (\d+)\] = \[(.*?)\]", source, re.S)
    listed = re.findall(r'"([^"]+)"', found[2])
    if len(listed) != int(found[1]):
        sys.exit(f"{constant} was not read right")
    return listed


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("out", nargs="?", type=Path, default=ROOT / "web/demo/server/site")
    parser.add_argument("--no-samples", action="store_true", help="Only play images added by the user")
    args = parser.parse_args()
    host, out = args.host, args.out
    if out.exists():
        if any(out.iterdir()) and not (out / "compiler/build.json").is_file():
            sys.exit(f"{out} is there and is not a demo site")
        shutil.rmtree(out)
    source = (ROOT / "blood/pkg/commands/web.blood").read_text()
    files, demo, web = host / "files", host / "demo", ROOT / "web/demo"
    title, compiler = out / "title", out / "compiler"
    for folder in (out, title, compiler):
        folder.mkdir(parents=True)

    # The home page and the phone's.
    for name in names(source, "SITE_FILES"):
        if name not in ("index.html", "site.json"):
            shutil.copy(files / name, out / name)
    shutil.copy(files / "home.html", out / "index.html")
    for name in ("remote.html", "remote.mjs", "phone-motion.mjs", "phone-touch.mjs", "phone-screen.mjs", "remote-boot.js", "compile-game.mjs", "link-game.mjs"):
        shutil.copy(files / name, out / name)
    for name in ("demo.mjs", "built-games.mjs", "samples.mjs", "service-worker.js", "404.html"):
        shutil.copy(web / name, out / name)
    shutil.copytree(host / "shell", out / "shell")

    # The page of every title. The service worker shows it under the title's own address.
    for name in names(source, "PAGE_FILES"):
        shutil.copy(files / name, title / name)
    for name in ("audio-stream.wasm", "graphics-bindings_bg.wasm", "files/webgpu-imports.mjs"):
        shutil.copy(host / name, title)
    shutil.copy(files / "graphics-bindings.mjs", title / "graphics-bindings.js")
    for folder in (out, title):
        for name in ("phone-rooms.mjs", "qr.mjs"):
            shutil.copy(web / name, folder / name)

    # The compiler. Games are built again when it changes.
    for name in ("compiler.wasm", "base.wasm"):
        shutil.copy(demo / name, compiler / name)
        (compiler / name).chmod(0o644)
    shutil.copy(web / "build-worker.mjs", compiler)
    parts = [compiler / "compiler.wasm", compiler / "base.wasm", compiler / "build-worker.mjs", out / "built-games.mjs", out / "compile-game.mjs", out / "link-game.mjs",
             title / "graphics-bindings_bg.wasm"]
    facts = json.loads((demo / "base.json").read_text())
    facts["graphics"] = digest(title / "graphics-bindings_bg.wasm")
    facts["version"] = hashlib.sha256("".join(map(digest, parts)).encode()).hexdigest()
    (compiler / "build.json").write_text(json.dumps(facts, indent=1) + "\n")

    marks = {
        out / "index.html": '<meta name="rewiind-demo" content="1">\n<meta name="rewiind-rooms" content="1">\n',
        title / "index.html": '<meta name="rewiind-rooms" content="1">\n',
        out / "remote.html": '<meta name="rewiind-rooms" content="1">\n',
    }
    if not args.no_samples:
        build_samples(host, out / "samples")
        marks[out / "index.html"] += '<meta name="rewiind-samples" content="1">\n'
    for page, mark in marks.items():
        text = page.read_text()
        if text.count("<title>") != 1:
            sys.exit(f"{page} has no single <title>")
        page.write_text(text.replace("<title>", mark + "<title>"))

    (out / "_headers").write_text(f"/*\n{SECURITY}  Cache-Control: no-cache\n")
    # Everything else is a plain file, which costs no request of the function.
    (out / "_routes.json").write_text(json.dumps({"version": 1, "include": ["/phone/*"], "exclude": []}) + "\n")

    # What the browser keeps for playing offline. Another site has another service worker, which copies it anew.
    kept = {}
    for path in sorted(out.rglob("*")):
        name = path.relative_to(out).as_posix()
        # A sample disc is fetched only on Start. The build worker keeps the
        # selected copy in OPFS, so the site cache mustn't download it too.
        if path.is_file() and path.suffix != ".iso" and name not in ("404.html", "service-worker.js", "_headers", "_routes.json"):
            # Pages serves these pages without their extensions.
            address = {"index.html": "./", "title/index.html": "title/", "remote.html": "remote", "samples/index.html": "samples/"}.get(name, name)
            kept[address] = digest(path)
    worker = out / "service-worker.js"
    text, blank = worker.read_text(), 'const VERSION = "", FILES = [];'
    if text.count(blank) != 1:
        sys.exit("the service worker has no place for the site's files")
    version = hashlib.sha256(json.dumps(kept).encode()).hexdigest()[:16]
    worker.write_text(text.replace(blank, f"const VERSION = {json.dumps(version)}, FILES = {json.dumps(list(kept))};"))

    for path in out.rglob("*"):
        if path.is_file() and path.stat().st_size > LIMIT:
            sys.exit(f"{path} is larger than a file of Cloudflare Pages may be")
    size = sum(path.stat().st_size for path in out.rglob("*") if path.is_file())
    print(f"{out}: {size / 1e6:.1f} MB")


if __name__ == "__main__":
    main()
