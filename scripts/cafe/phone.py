"""Be the phone of a title that plays in a real window: pictures, touches, buttons, motion, and who is let in. Needs Pillow.

The title colours the GamePad's screen by what the GamePad holds, so that each answer of the program is a picture.
Shows a window for about 15 seconds."""
import argparse
import http.client
import io
import json
import os
from pathlib import Path
import re
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlparse

from PIL import Image

from check import ROOT
from graphics import Guest, VIDEO
from play import ID, TV
from program import DATA, load

RECORDS, STATUS = DATA + 0x400, DATA + 0x800
A, B = 0x8000, 0x4000


def rotated(to, source, shift, first, last):
    return 21 << 26 | source << 21 | to << 16 | shift << 11 | first << 6 | last << 1


def title():
    """Red is how far right the touch is, and green and blue are the buttons."""
    p = Guest()
    p.gx("SetTVBuffer", VIDEO + 0x1000000, 0x12C000, 1, 0x1A, 1), p.gx("SetDRCBuffer", VIDEO + 0x2000000, 0x32A000, 1, 0x1A, 2)
    p.gx("SetTVEnable", 1), p.gx("SetDRCEnable", 1)
    pixels = [DATA + 0x4000, DATA + 0x5000]
    for i, at in enumerate(pixels):
        p.put(at - DATA, TV * 256)
        p.surface(RECORDS + 0x100 * i, 2, 2, 0x1A, 16, at, usage=2), p.gx("InitColorBufferRegs", RECORDS + 0x100 * i)
    start = len(p.code)
    p.call("VPADRead", 0, STATUS, 1, STATUS + 0x200)
    p.code += [*load(11, STATUS), 0x808B0000, 0x80AB0050, rotated(4, 4, 8, 8, 23), rotated(5, 5, 20, 0, 7), 0x7C832B78, 0x606300FF, *load(11, pixels[1])]
    p.code += [0x906B0000 | 4 * i for i in range(256)]
    p.gx("Invalidate", 0x42, pixels[1], 0x400)
    p.gx("CopyColorBufferToScanBuffer", RECORDS, 1), p.gx("CopyColorBufferToScanBuffer", RECORDS + 0x100, 4)
    p.gx("SwapScanBuffers"), p.gx("Flush"), p.gx("WaitForVsync")
    p.code.append(0x48000000 | 4 * (start - len(p.code)) & 0x3FFFFFC)
    return p.image()


def write_title(folder):
    (folder / "title/code").mkdir(parents=True), (folder / "title/content").mkdir()
    (folder / "title/code/Test.rpx").write_bytes(title())
    (folder / "title/code/app.xml").write_text(f"<app><title_id>{ID}</title_id><title_version>0010</title_version></app>")
    (folder / "config.json").write_text("{}")


def play(exe, folder, *options):
    """Starts the title. Returns the process and the link for a phone."""
    process = subprocess.Popen([exe, "wii-u", "play", folder / "title", "--storage", folder / "store", "--config", folder / "config.json", "--no-audio",
                                "--phone", *options], stderr=subprocess.PIPE, text=True,
                               env={**os.environ, "REWIIND_WINDOW_INACTIVE": "1", "REWIIND_TEST_DIRECTORY": str(folder)})
    said = []
    for line in process.stderr:
        said.append(line)
        if found := re.search(r"open (https://\S+)", line):
            threading.Thread(target=lambda: said.extend(process.stderr), daemon=True).start()
            return process, found[1], said
    sys.exit("The program gave no link: " + "".join(said))


class Phone:
    def __init__(self, link):
        place = urlparse(link)
        self.host, self.secret, self.number, self.seen = place.netloc, place.fragment, 0, 0
        self.line = self.connect()
        self.token, self.pictures, self.came = "", [], threading.Condition()

    def connect(self):
        return http.client.HTTPSConnection(self.host, timeout=5, context=ssl._create_unverified_context())

    def ask(self, method, path, body=b"", headers=None, line=None):
        line = line or self.line
        line.request(method, path, body, {"ReWiind-Phone": "1", "ReWiind-Token": self.token, **(headers or {})})
        return line.getresponse()

    def status(self, *args, **kwargs):
        reply = self.ask(*args, **kwargs)
        reply.read()
        return reply.status

    def join(self, secret=None):
        reply = self.ask("POST", "/__pad/join", json.dumps({"secret": secret or self.secret}))
        said = json.loads(reply.read())
        self.token = said.get("token", "")
        return reply.status

    def hold(self, buttons=0, pressed=0, sticks=(0, 0, 0, 0), touch=None, tapped=False, motion=None):
        self.number += 1
        flags = (touch is not None and not tapped) | tapped * 2 | (motion is not None) * 4
        body = struct.pack("<BBHIII4h2H6fI", 1, flags, 0, self.number, buttons, pressed, *sticks, *(touch or (0, 0)), *(motion or [0] * 6), self.seen)
        return self.status("POST", "/__pad/held", body)

    def watch(self, slow=False):
        """Reads pictures on a thread. A slow phone never says that it has them."""
        line = self.connect()
        reply = self.ask("GET", "/__pad/pictures", line=line)
        assert reply.status == 200, reply.status

        def read():
            while len(head := reply.read(16)) == 16:
                size, number, width, height, _ = struct.unpack("<IIHHI", head)
                if size:
                    data = reply.read(size)
                    with self.came:
                        self.pictures.append((time.monotonic(), number, width, height, data))
                        self.seen = self.seen if slow else number
                        self.came.notify_all()
        threading.Thread(target=read, daemon=True).start()

    def colour(self, wanted, seconds=3, answer=True):
        """Waits for the next picture of this colour, and says when it came. Without an answer the phone stays silent."""
        end, last = time.monotonic() + seconds, None
        while time.monotonic() < end:
            with self.came:
                if not self.came.wait_for(lambda: len(self.pictures) > self.looked, 0.02):
                    continue
                when, _, _, _, data = self.pictures[self.looked]
            self.looked += 1
            last = Image.open(io.BytesIO(data)).convert("RGB").getpixel((427, 240))
            if all(abs(a - b) < 8 for a, b in zip(last, wanted)):
                return when
            if answer:
                self.hold(**self.held)
        raise AssertionError(f"no picture of {wanted}, the last was {last}")

    # What is held while it waits, and how many pictures it has looked at.
    held, looked = {}, 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/rewiind")
    exe = parser.parse_args().exe.resolve()
    (ROOT / "target").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as folder:
        folder = Path(folder)
        write_title(folder)
        shot = folder / "window.png"
        process, link, said = play(exe, folder, "--layout", "gamepad", "--record", folder / "record", "--window-png", shot, "--seconds", "12")
        try:
            check(link)
            assert process.wait(30) == 0, "".join(said)
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(10)
        lines = (folder / "record/lines.txt").read_text()
        # A tap between two looks, a touch, both sticks, and motion.
        for wanted in (r"pad 00008000,0,0,0,0,-1", r"pad 00000000,0,0,0,0,4080,", r"pad \w+,32767,0,0,-32767,", r"pad .*-0.5"):
            assert re.search(wanted, lines), (wanted, lines)
        assert re.findall(r"pad .*", lines)[-1].startswith("pad 00000000,0,0,0,0,-1"), lines
        # The phone gets the title's picture, and the window too once a phone is there.
        red, green, blue = Image.open(shot).convert("RGB").getpixel((100, 300))
        assert max(red, green, blue) < 24, (red, green, blue)
    print("A phone is the GamePad of a title: pictures, touches, buttons, sticks, motion and who is let in")


def check(link):
    phone = Phone(link)
    page = phone.ask("GET", "/")
    assert page.status == 200 and b"gamepad.mjs" in page.read() and "default-src 'self'" in page.headers["Content-Security-Policy"]
    for path, status in {"/gamepad.mjs": 200, "/phone-motion.mjs": 200, "/phone-touch.mjs": 200, "/phone-screen.mjs": 200, "/picture-stream.mjs": 200,
                         "/remote-boot.js": 200, "/remote.html": 404, "/../config.json": 404, "/__pad/nothing": 404}.items():
        assert phone.status("GET", path) == status, path
    # Nobody gets in from another page, under another name, without the secret or with its start.
    assert phone.status("GET", "/", headers={"Host": "example.org"}) == 400
    assert phone.status("POST", "/__pad/join", headers={"Origin": "https://example.org"}) == 403
    assert phone.status("POST", "/__pad/join", headers={"ReWiind-Phone": "0"}) == 403
    assert phone.status("POST", "/__pad/join", headers={"Sec-Fetch-Site": "cross-site"}) == 403
    assert phone.join("0" * 32) == 404 and phone.join(phone.secret[:-1]) == 404 and phone.hold() == 410
    assert phone.status("GET", "/__pad/pictures") == 410
    assert phone.join() == 200 and phone.hold() == 204 and phone.status("POST", "/__pad/held", b"\1" * 55) == 400
    phone.watch()
    phone.colour((0, 0, 0))
    _, _, width, height, _ = phone.pictures[0]
    assert (width, height) == (854, 480)

    # A tap that is over before the record leaves, then what is held.
    delays = []
    phone.hold(pressed=A)
    phone.colour((0, 128, 0)), phone.colour((0, 0, 0))
    phone.hold(touch=(4080, 2000), tapped=True)
    phone.colour((255, 0, 0)), phone.colour((0, 0, 0))
    for i in range(12):
        phone.held = {"touch": (16 * 16 * (i % 2 * 8 + 4), 100), "buttons": B}
        start = time.monotonic()
        phone.hold(**phone.held)
        delays.append(phone.colour((16 * (i % 2 * 8 + 4), 64, 0)) - start)
    phone.held = {"sticks": (32767, 0, 0, -32768), "motion": (0, -0.5, 0.25, 0, 1, 0)}
    phone.hold(**phone.held)
    time.sleep(0.1)
    # Silence lets go.
    phone.held = {"buttons": A}
    phone.hold(**phone.held)
    phone.colour((0, 128, 0))
    last = time.monotonic()
    phone.hold(**phone.held)
    silent = phone.colour((0, 0, 0), answer=False) - last
    assert 0.8 < silent < 1.6, silent
    numbers = [number for _, number, _, _, _ in phone.pictures]
    assert numbers == sorted(set(numbers)) and len(numbers) < 80, "pictures that did not change were sent"

    # A phone that does not keep up gets two pictures at most, and another phone takes its place.
    slow = Phone(link)
    assert slow.join() == 200 and phone.hold() == 410
    slow.watch(slow=True)
    for i in range(6):
        slow.hold(buttons=A if i % 2 else B)
        time.sleep(0.1)
    assert len(slow.pictures) == 2, len(slow.pictures)
    delays.sort()
    print(f"From a touch to its picture: {1000 * delays[len(delays) // 2]:.0f} ms, at most {1000 * delays[-1]:.0f} ms")


if __name__ == "__main__":
    sys.exit(main())
