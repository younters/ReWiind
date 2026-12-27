"""Draw the synthetic scenes of shaders.py in software and on the GPU, and compare what is shown with a tolerance."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import graphics
from graphics import OUT, ROOT, VIDEO, PERIOD, cases
import shaders
from shaders import Scene
from program import DATA

SCREEN = VIDEO + 0x1000000
SHOWN = DATA + 0x2000
WIDTH, HEIGHT = 640, 480


def show(p):
    """Put each target on the screen."""
    for slot in range(len(p.formats)):
        p.gx("CopyColorBufferToScanBuffer", SHOWN + 0x100 * slot, 1), p.gx("SwapScanBuffers"), p.gx("DrawDone"), p.gx("WaitForVsync")
        p.frames.append(p.formats[slot])


def target(self, slot, form, mode=4, aa=0):
    if slot == 0:
        self.formats, self.frames = [], []
        self.gx("CalcTVSize", 1, 0x1A, 2, OUT, OUT + 4), self.gx("SetTVBuffer", SCREEN, self.peek(OUT), 1, 0x1A, 2), self.gx("SetTVEnable", 1)
    original(self, slot, form, mode, aa)
    at = SHOWN + 0x100 * slot
    self.surface(at, self.width, self.height, form, mode, graphics.COLOUR + 0x20000 * slot, aa=aa, usage=2)
    if aa:
        self.write(at + 128, graphics.AUX + 0x10000 * slot, 0x10000)
    self.gx("InitColorBufferRegs", at)
    self.formats.append(form)


def shown(self, *draws):
    for name, *args in draws:
        self.gx(name, *args)
    show(self)


# A count of samples or a digest of memory would keep the draws in software.
original, Scene.target, Scene.shown = Scene.target, target, shown
Scene.begin = Scene.end = lambda self, kind=0: None
Scene.look = lambda self: None


def run(exe, path, renderer, folder, frames, limit):
    folder.mkdir(parents=True, exist_ok=True)
    report = folder / "report.json"
    for old in [report, *folder.glob("gx2-*.png")]:
        old.unlink(missing_ok=True)
    command = [exe, "run", path, "--application", "--renderer", renderer, "--max-cycles", str(limit), "--report", report,
               "--png", folder, ",".join(map(str, range(frames)))]
    result = subprocess.run(command, capture_output=True, text=True, timeout=60)
    assert report.exists(), result.stderr[-400:]
    return json.loads(report.read_text())


def differences(a, b, width, height, tolerance):
    """The texels that differ by more than the tolerance in a channel, and the largest difference."""
    out, most = 0, 0
    for y in range(height):
        for x in range(width):
            at = 3 * ((2 * y + 1) * HEIGHT // (2 * height) * WIDTH + (2 * x + 1) * WIDTH // (2 * width))
            d = max(abs(i - j) for i, j in zip(a[at:at + 3], b[at:at + 3]))
            out, most = out + (d > tolerance), max(most, d)
    return out, most


def one(exe, case, tolerance, keep):
    label, p, limit = case
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as folder:
        folder = Path(folder) if not keep else keep / label
        folder.mkdir(parents=True, exist_ok=True)
        path = folder / "Test.rpx"
        path.write_bytes(p.image())
        try:
            reports = [run(exe, path, name, folder / name, len(p.frames), limit) for name in ("software", "metal")]
        except (AssertionError, subprocess.TimeoutExpired) as error:
            return label, [], Counter(), str(error)[:300]
        found = []
        for i, form in enumerate(p.frames):
            files = [folder / name / f"gx2-tv-{i}.png" for name in ("software", "metal")]
            if not files[0].exists() and not files[1].exists():
                continue
            if not all(f.exists() for f in files):
                return label, found, Counter(), f"frame {i} is missing"
            a, b = (graphics.pixels(f)[1] for f in files)
            found.append((i, form, *differences(a, b, p.width, p.height, tolerance), p.width * p.height))
        renderer = reports[1]["gx2"]["renderer"]
        why = Counter({k: v for k, v in renderer["fallbacks"].items()})
        why["drawn on the GPU"] = renderer["draws"]
        stops = [r["stop"] for r in reports]
        return label, found, why, "" if stops[0] == stops[1] else f"stops {stops}"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/wii-u-metal")
    parser.add_argument("--only", default="")
    parser.add_argument("--count", type=int, default=30, help="random programs of each kind")
    parser.add_argument("--tolerance", type=int, default=6, help="of 255, in a channel")
    parser.add_argument("--share", type=float, default=0.03, help="of the texels that may differ more, such as edges")
    parser.add_argument("--keep", type=Path, help="keep programs, reports and frames here")
    parser.add_argument("--jobs", type=int, default=4)
    args = parser.parse_args()
    for group in (shaders.indices, shaders.packets, shaders.conditions, shaders.uniforms, shaders.geometry):
        group()
    shaders.states(args.count), shaders.textures(args.count)
    chosen = [(label, p, PERIOD * 200) for label, p, _, _, stop in cases if stop == "returned" and args.only in label and getattr(p, "frames", None)]
    total, bad, frames = Counter(), 0, 0
    (ROOT / "target").mkdir(exist_ok=True)
    with ThreadPoolExecutor(args.jobs) as pool:
        for label, found, why, error in pool.map(lambda c: one(args.exe.resolve(), c, args.tolerance, args.keep and args.keep.resolve()), chosen):
            wrong = [f"{i} ({form:x}): {n} of {size}, most {most}" for i, form, n, most, size in found if n > max(2, args.share * size)]
            total.update(why)
            frames += len(found)
            bad += bool(wrong or error)
            if wrong or error:
                print(f"DIFFERENT {label}: {error} {'; '.join(wrong)}", {k: v for k, v in why.items()})
    print(f"{len(chosen) - bad} of {len(chosen)} programs look the same, {frames} frames")
    for reason, count in total.most_common():
        print(f"{count:6} {reason}")
    sys.exit(1 if bad else 0)
