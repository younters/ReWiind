"""Play a synthetic title in a real window: picture, sound, speed, saves and system files. Shows windows for about 20 seconds."""
import argparse
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tempfile
import zlib

from check import ROOT
from graphics import Guest, VIDEO
from program import DATA, load

ID = "0005000012345600"
SYSTEM = "0005001b/10056000/content/face.bin"
TEXT, CLIENT, BLOCK, HANDLE = DATA + 0x100, DATA + 0x1000, DATA + 0x2C00, DATA + 0x300
COUNT, FOUND, TURNS = VIDEO + 0x800000, VIDEO + 0x800040, DATA + 0x380
WAVE, OFFSETS, VOLUME, SENDS = DATA + 0x3800, DATA + 0x3C00, DATA + 0x3C20, DATA + 0x3C40
RECORDS = DATA + 0x400
TV, PAD = bytes([200, 40, 20, 255]), bytes([20, 60, 220, 255])


def title(frames):
    """Shows a colour on each screen, plays a tone, and counts its runs in its save. Its status is that count, and 16 more
    for each count in the system file."""
    p = Guest()
    texts = {}
    at = TEXT
    for text in ("count", "r", "w", "/vol/storage_mlc01/sys/title/" + SYSTEM):
        p.put(at - DATA, text.encode() + b"\0")
        texts[text] = at
        at += len(text) + 1
    p.write(COUNT, bytes(64)), p.write(FOUND, bytes(64))
    p.call("FSAddClient", CLIENT, 0), p.call("FSInitCmdBlock", BLOCK)
    p.call("SAVEInit"), p.call("SAVEInitSaveDir", 0xFF)

    def read(at, function, *args):
        """Read a word, if there is the file."""
        status = p.call(function, CLIENT, BLOCK, *args, HANDLE, -1)
        p.value(3, status)
        p.code += [0x2C030000, 0]  # bne over it
        start = len(p.code)
        p.call("FSReadFile", CLIENT, BLOCK, at, 1, 4, p.peek(HANDLE), 0, -1), p.call("FSCloseFile", CLIENT, BLOCK, p.peek(HANDLE), -1)
        p.code[start - 1] = 0x40820000 | 4 * (len(p.code) - start + 1)

    read(COUNT, "SAVEOpenFile", 0xFF, texts["count"], texts["r"])
    read(FOUND, "FSOpenFile", texts["/vol/storage_mlc01/sys/title/" + SYSTEM], texts["r"])
    p.peek(COUNT)
    p.code += [0x38630001, *load(11, COUNT), 0x906B0000]
    p.call("SAVEOpenFile", CLIENT, BLOCK, 0xFF, texts["count"], texts["w"], HANDLE, -1)
    p.call("FSWriteFile", CLIENT, BLOCK, COUNT, 1, 4, p.peek(HANDLE), 0, -1), p.call("FSCloseFile", CLIENT, BLOCK, p.peek(HANDLE), -1)
    p.call("SAVEFlushQuota", CLIENT, BLOCK, 0xFF, -1)

    p.put(WAVE - DATA, b"".join(struct.pack(">h", 12000 if i // 50 % 2 else -12000) for i in range(400)))
    p.put(OFFSETS - DATA, struct.pack(">HHIIII", 10, 1, 0, 399, 0, WAVE), ), p.put(VOLUME - DATA, 0x80000000)
    p.put(SENDS - DATA, 0x80000000, 0, 0, 0, 0x80000000)
    p.call("AXInit")
    voice = p.call("AXAcquireVoice", 15, 0, 0)
    p.call("AXSetVoiceOffsets", voice, OFFSETS), p.call("AXSetVoiceType", voice, 0), p.call("AXSetVoiceSrcType", voice, 0), p.call("AXSetVoiceVe", voice, VOLUME)
    p.call("AXSetVoiceDeviceMix", voice, 0, 0, SENDS), p.call("AXSetVoiceDeviceMix", voice, 1, 0, SENDS), p.call("AXSetVoiceState", voice, 1)

    p.gx("SetTVBuffer", VIDEO + 0x1000000, 0x12C000, 1, 0x1A, 1), p.gx("SetDRCBuffer", VIDEO + 0x2000000, 0x32A000, 1, 0x1A, 2)
    p.gx("SetTVEnable", 1), p.gx("SetDRCEnable", 1)
    for i, colour in enumerate((TV, PAD)):
        pixels = DATA + 0x4000 + 0x1000 * i
        p.put(pixels - DATA, colour * 256)
        p.surface(RECORDS + 0x100 * i, 2, 2, 0x1A, 16, pixels, usage=2), p.gx("InitColorBufferRegs", RECORDS + 0x100 * i)
    p.put(TURNS - DATA, frames)
    # Drawn once for each buffer, then only shown, so that the software renderer has little to do.
    for _ in range(2):
        p.gx("CopyColorBufferToScanBuffer", RECORDS, 1), p.gx("CopyColorBufferToScanBuffer", RECORDS + 0x100, 4)
        p.gx("SwapScanBuffers"), p.gx("Flush"), p.gx("WaitForVsync")
    start = len(p.code)
    p.gx("MarkScanBufferCopied", 1), p.gx("MarkScanBufferCopied", 4)
    p.gx("SwapScanBuffers"), p.gx("Flush"), p.gx("WaitForVsync")
    p.peek(TURNS)
    p.code += [0x3463FFFF, *load(11, TURNS), 0x906B0000]  # addic. r3, r3, -1
    p.code.append(0x40820000 | 4 * (start - len(p.code)) & 0xFFFC)
    p.peek(FOUND)
    p.code += [0x54632036, *load(11, COUNT), 0x816B0000, 0x7C635A14, 0x7FC803A6, 0x4E800020]
    return p.image()


def picture(path):
    """The rows of a PNG without interlacing whose rows are not filtered, or are filtered by the simple kinds."""
    data = path.read_bytes()
    width, height, _, kind = struct.unpack_from(">IIBB", data, 16)
    size = {2: 3, 6: 4}[kind]
    at, packed = 8, b""
    while at < len(data):
        count, name = struct.unpack_from(">I4s", data, at)
        if name == b"IDAT":
            packed += data[at + 8:at + 8 + count]
        at += count + 12
    raw = zlib.decompress(packed)
    stride = width * size
    assert all(raw[y * (stride + 1)] == 0 for y in range(height)), "filtered rows"
    return width, height, lambda x, y: tuple(raw[int(y * height) * (stride + 1) + 1 + int(x * width) * size:][:3])


def near(a, b):
    return all(abs(x - y) < 12 for x, y in zip(a, b))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/rewiind")
    parser.add_argument("--renderer", choices=("software", "metal", "vulkan"), help="default: the best one here")
    args = parser.parse_args()
    exe, renderer = args.exe.resolve(), ["--renderer", args.renderer] if args.renderer else []
    (ROOT / "target").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as folder:
        folder = Path(folder)
        (folder / "title/code").mkdir(parents=True), (folder / "title/content").mkdir()
        (folder / "title/code/Test.rpx").write_bytes(title(180))
        (folder / "title/code/app.xml").write_text(f"<app><title_id>{ID}</title_id><title_version>0010</title_version></app>")
        (folder / "config.json").write_text('{"real_remotes": false}')
        system = folder / "system" / SYSTEM
        system.parent.mkdir(parents=True), system.write_bytes(struct.pack(">I", 1))
        save = folder / "store" / ID / "common.save"

        def play(*options, seconds=20):
            command = [exe, "wii-u", "play", folder / "title", "--storage", folder / "store", "--config", folder / "config.json",
                       "--volume", "0.01", "--seconds", str(seconds), *renderer, *options]
            result = subprocess.run(command, capture_output=True, text=True, timeout=seconds + 40,
                                    env={**os.environ, "REWIIND_WINDOW_INACTIVE": "1", "REWIIND_TEST_DIRECTORY": str(folder)})
            return result.returncode, result.stderr

        def status(text):
            found = re.search(r"ended with status (\d+)", text)
            assert found, text
            return int(found[1])

        shot, beside = folder / "window.png", folder / "window-gamepad.png"
        # Where each screen is, by layout.
        places = {"inset": ((0.3, 0.3, TV), (0.9, 0.9, PAD)), "beside": ((0.25, 0.5, TV), (0.75, 0.5, PAD)), "tv": ((0.5, 0.5, TV), (0.95, 0.95, TV)), "gamepad": ((0.5, 0.5, PAD),),
                  "windows": ((0.5, 0.5, TV), (0.95, 0.95, TV))}
        if sys.platform != "darwin":
            del places["windows"]  # It needs Metal.
        # The GPU renderer of the other system is refused, and nothing is saved.
        if not renderer:
            code, text = play("--renderer", "vulkan" if sys.platform == "darwin" else "metal", seconds=2)
            assert code == 1 and "needs Metal on a Mac" in text and not save.exists(), text
        for run, (layout, points) in enumerate(places.items(), start=1):
            code, text = play("--layout", layout, "--window-png", shot, *(["--system", folder / "system"] if run == 2 else []))
            print(layout, text.strip().splitlines()[-1])
            assert renderer or "the processor draws" not in text, text
            assert code == 0 and status(text) == run + (16 if run == 2 else 0), (code, text)
            speed, drawn, peak, gaps = re.search(r"at ([\d.]+) %.* (\d+) pictures, the loudest sound ([\d.e-]+), (\d+) gaps", text).groups()
            assert float(speed) > 97 and float(peak) > 0, text
            assert int(gaps) <= 6, text
            _, _, pixel = picture(shot)
            for x, y, colour in points:
                assert near(pixel(x, y), colour), (layout, x, y, pixel(x, y))
            # Only this layout has a second window, with the GamePad's picture alone.
            assert beside.exists() == (layout == "windows"), layout
        if "windows" in places:
            width, height, pixel = picture(beside)
            assert abs(width * 480 - height * 854) <= 1000, (width, height)
            for x, y in ((0.5, 0.5), (0.05, 0.05), (0.95, 0.95)):
                assert near(pixel(x, y), PAD), (x, y, pixel(x, y))
        good = save.read_bytes()
        save.write_bytes(good[:-1] + bytes([good[-1] ^ 1]))
        broken = save.read_bytes()
        code, text = play(seconds=2)
        assert code == 1 and "stays as it is" in text and save.read_bytes() == broken, text
        save.write_bytes(good)
        code, text = play("--no-audio", seconds=1)
        assert code == 0 and "ended with" not in text and save.read_bytes() != good, text
    print("A title plays in a window: pictures, sound, saves and system files")


if __name__ == "__main__":
    sys.exit(main())
