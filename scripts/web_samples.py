"""Prepare just the three licensed homebrew games used by the hosted demo.

Pin the games and their notices together. Never scan the developer's library or
copy any game modules into the site. The browser builds its own on first play.
"""

import hashlib
import json
import shutil
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "web/demo/samples"
CACHE = ROOT / "target/web-samples"
RAW = "https://raw.githubusercontent.com"
TRIANGLE = f"{RAW}/bobjrsenior/Triangle_Transmission/5707774829def811b99135ad316de625e4baebaf"
DEVKIT = "devkitpro/devkitppc@sha256:04bab308c032848c1ca5a09c02b4aaa4d505efd7996aab05b9a4eb15231b2868"

INPUTS = {
    "crater.dol": ("https://github.com/nxs8739/crater-crackdown/releases/download/v1.2/crater_crackdown.dol",
                   "fd8a3bff60d74bdec3ca5b2c3f8072c76fc749da12055653896e4dbae1703367"),
    "crater.txt": (f"{RAW}/nxs8739/crater-crackdown/v1.2/LICENSE",
                   "c41f0d15b7217541c8bbdd9e0d7cb2f9a839a3972b6cfdcf4b5c66e1618d608c"),
    "maze.dol": ("https://github.com/joyrider3774/mazethingie_embedded/releases/download/v1.1/GameCube_Mazethingie.dol",
                 "6674e2d3acc275516ab2f8b8c40aa63db5f913186de3e15edd87c54193a5f830"),
    "maze.txt": (f"{RAW}/joyrider3774/mazethingie_embedded/v1.1/LICENSE",
                 "e592fd646d02eafb1d48f5f57ac61d482c18c4ef25596f445408514084a5b289"),
    "triangle.c": (f"{TRIANGLE}/source/GGJ2018.c",
                   "40fc5d2808d3b970de3a82bc27f13d7f064ba87eabb6c63cdd89cc250070b57b"),
    "triangle.txt": (f"{TRIANGLE}/LICENSE",
                     "88d9b4eb60579c191ec391ca04c16130572d7eedc4a86daa58bf28c6e14c9bcd"),
    # These versions of libogc, ASND and Newlib are shared by the samples.
    "runtime.txt": (f"{RAW}/nxs8739/crater-crackdown/f78945158eef854149a955dca8e2e9535b21e962/THIRD_PARTY_LICENSES.md",
                    "af4482b8c612daa8c0e5b9624fbe6691dedc0a620b46aa9fef1fa22abe0b845a"),
}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def fetch(name):
    url, expected = INPUTS[name]
    path = CACHE / name
    if path.exists() and digest(data := path.read_bytes()) == expected:
        return data
    data = subprocess.check_output(["curl", "-q", "-fsSL", "--proto", "=https", "--retry", "2",
                                    "--max-time", "90", url])
    if digest(data) != expected:
        sys.exit(f"Unexpected contents of {url}. Check the release and its license before updating the pin.")
    path.write_bytes(data)
    return data


def triangle():
    # Use only the game's own data types, rules and input loop. The original
    # graphics example is not part of this build.
    source = fetch("triangle.c").decode()

    def section(first, end):
        return source[source.index(first):source.index(end, source.index(first))]

    rules = (section("#define MAX_PLAYER_COUNT", "static u32 fb") +
             section("static Player players", "static void *frameBuffer") +
             section("static s32 inititializePlayers", "//-----") +
             "static void play(void) {\n" + section("// Initialize Players", "draw(view)") +
             "present(padStatus);\n}\n}\n")
    # Player three originally spawned on top of player one. Empty controller
    # slots and eliminated players could also absorb shots without a visible target.
    rules = rules.replace("players[2].yPos = 1.75f", "players[2].yPos = -1.75f")
    rules = rules.replace("if(j != bullets[i].ownerNumber)",
                          "if(j != bullets[i].ownerNumber && players[j].active && !players[j].dead)")
    if not shutil.which("docker"):
        sys.exit("Triangle Transmission needs Docker. Use --no-samples to build the library alone.")
    with tempfile.TemporaryDirectory(dir=CACHE) as directory:
        work = Path(directory)
        (work / "game.inc").write_text(rules)
        shutil.copy(SOURCE / "triangle.c", work / "video.c")
        subprocess.run(["docker", "run", "--rm", "--network=none", "-v", f"{work}:/work", "-w", "/work",
                        DEVKIT, "sh", "-ec", """
            "$DEVKITPPC/bin/powerpc-eabi-gcc" -std=gnu17 -Wall -O2 -DGEKKO -mogc -mcpu=750 -meabi -mhard-float \
                -I"$DEVKITPRO/libogc/include" video.c -L"$DEVKITPRO/libogc/lib/cube" -logc -lm -o triangle.elf
            elf2dol triangle.elf triangle.dol
        """], check=True)
        return (work / "triangle.dol").read_bytes()


def disc(code, name, dol, files):
    """A small unencrypted GameCube image. ReWiind starts the DOL directly."""
    def align(number, size):
        return (number + size - 1) // size * size

    start = 0x4000
    data = bytearray(start)
    data[:6] = code.encode("ascii")
    struct.pack_into(">I", data, 0x1c, 0xc2339f3d)
    data[0x20:0x20 + len(name)] = name.encode("ascii")
    struct.pack_into(">I", data, 0x458, 1)
    data.extend(dol)
    table = align(len(data), 32)
    count = len(files) + 1
    names = b"".join(key.encode("ascii") + b"\0" for key in files)
    size = align(12 * count + len(names), 4)
    struct.pack_into(">4I", data, 0x420, start, table, size, size)
    data.extend(bytes(table + 12 * count - len(data)) + names)
    struct.pack_into(">3I", data, table, 0x01000000, 0, count)
    offset = 0
    for index, (filename, content) in enumerate(files.items(), 1):
        data.extend(bytes(-len(data) % 32))
        struct.pack_into(">3I", data, table + 12 * index, offset, len(data), len(content))
        data.extend(content)
        offset += len(filename) + 1
    data.extend(bytes(-len(data) % 0x8000))
    return data


def build_samples(host, output):
    CACHE.mkdir(parents=True, exist_ok=True)
    output.mkdir()
    shutil.copy(SOURCE / "index.html", output)
    runtime = fetch("runtime.txt")
    (output / "runtime.txt").write_bytes(runtime)
    catalog = []
    for sample in json.loads((SOURCE / "games.json").read_text()):
        slug = sample["slug"]
        notice = fetch(slug + ".txt")
        dol = triangle() if slug == "triangle" else fetch(slug + ".dol")
        if slug == "triangle":
            notice += b"\nReWiind video adapter\n\n" + (ROOT / "LICENSE").read_bytes()
        (output / f"{slug}.txt").write_bytes(notice)
        image = disc(sample["code"], sample["name"], dol, {"LICENSE.txt": notice, "RUNTIME.txt": runtime})
        part = digest(image)
        path = output / f"{slug}-{part[:12]}.iso"
        path.write_bytes(image)
        # Ask the real compiler for the title key rather than duplicating the
        # disc identity algorithm. The test module never goes into the site.
        with tempfile.TemporaryDirectory() as temp:
            result = subprocess.check_output(["node", ROOT / "web/compile-check.mjs", host, path, temp])
            game = json.loads(result)
        if game["code"] != sample["code"] or game["console"] != "GameCube":
            sys.exit(f"Unexpected identity for {slug}")
        catalog.append(dict(sample, file=path.name, sha256=part, key=game["key"]))
    (output / "catalog.json").write_text(json.dumps(catalog, indent=2) + "\n")
