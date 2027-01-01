"""Open the HOME screen over a synthetic title in real windows: over each layout, its choices, and by a phone.

Nobody presses anything: the program reads what happens when from a file. Shows windows for about a minute. Needs Pillow."""
import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

from check import ROOT
from phone import Phone, play as play_with_phone
from play import ID, PAD, TV, near, picture, title

HZ = 1_243_125_000
# Where each screen is, by layout, away from what the HOME screen draws.
PLACES = {"inset": ((0.3, 0.3, TV), (0.9, 0.9, PAD)), "beside": ((0.25, 0.5, TV), (0.75, 0.5, PAD)), "tv": ((0.5, 0.5, TV), (0.95, 0.95, TV)), "gamepad": ((0.5, 0.5, PAD),),
          "windows": ((0.5, 0.5, TV), (0.95, 0.95, TV))}
# Where the screen has its buttons in a window of 960 by 540: the tiles, two choices on the card of the layouts, and an answer.
SCREENS, GAMEPAD, RESET, LAYOUT_TV, KEYS_REMOTE, YES = (0.28, 0.33), (0.5, 0.33), (0.66, 0.5), (0.36, 0.51), (0.64, 0.425), (0.61, 0.565)
HOME, B = 2, 0x4000


def write_steps(folder, steps):
    (folder / "steps.txt").write_text("".join(f"{time} {what}\n" for time, what in steps))


def words(text):
    return {word: int(cycle) for word, cycle in re.findall(r"Wii U: (\w+) at (\d+) cycles\n", text)}


def click(place):
    return f"click {place[0]} {place[1]}"


def play(exe, folder, steps, *options, seconds=8):
    """Plays with these steps. Returns the lines of the log, and the title's cycle at each word that a step tells."""
    write_steps(folder, steps)
    command = [exe, "wii-u", "play", folder / "title", "--storage", folder / "store", "--config", folder / "config.json", "--volume", "0.01", "--seconds", str(seconds), *options]
    result = subprocess.run(command, capture_output=True, text=True, timeout=60)
    assert result.returncode == 0, result.stderr
    return result.stderr, words(result.stderr)


def end(text):
    """The title's status and its cycles."""
    found = re.search(r"ended with status (\d+)", text)
    assert found, text
    return int(found[1]), int(re.search(r"Wii U: (\d+) cycles at", text)[1])


def differs(a, b):
    """How much of a picture is another."""
    (width, height, one), (_, _, other) = a, b
    points = [(x / 40 + 0.01, y / 24 + 0.01) for x in range(40) for y in range(24)]
    return sum(not near(one(x, y), other(x, y)) for x, y in points) / len(points)


def choose(exe, folder, shots):
    """Another layout, the keys as a Remote, and the title from its start, all from the screen. Returns the title's status."""
    after = shots / "chosen.png"
    text, told = play(exe, folder, [(0.6, "key escape"), (1.3, click(SCREENS)), (1.9, click(LAYOUT_TV)), (2.2, "key escape"), (2.6, click(GAMEPAD)), (3.2, click(KEYS_REMOTE)),
                                    (3.5, f"picture {shots / 'remote.png'}"), (3.7, "key escape"), (4.1, click(RESET)), (4.7, f"picture {shots / 'ask.png'}"), (4.8, "tell paused"), (4.9, click(YES)),
                                    (6.0, "tell anew"), (6.1, f"picture {after}")])
    status, cycles = end(text)
    print("choices", {word: round(cycle / HZ, 2) for word, cycle in told.items()}, text.strip().splitlines()[-1])
    # The cycles of both runs count, and the second began at nought.
    assert 0.2 * HZ < told["paused"] < 0.8 * HZ and 0.7 * HZ < told["anew"] < 1.3 * HZ, told
    _, _, pixel = picture(after)
    assert near(pixel(0.9, 0.9), TV) and near(pixel(0.5, 0.5), TV), "the layout stayed"
    return status


def by_phone(exe, folder, shots):
    """A phone that is the GamePad opens the screen, chooses with a finger, and goes back with its buttons."""
    after = shots / "phone-after.png"
    write_steps(folder, [(0.3, "tell ready"), (2.6, f"picture {shots / 'phone.png'}"), (2.7, "tell open"), (4.4, "tell still"), (6.3, "tell on"), (6.4, f"picture {after}")])
    process, link, said = play_with_phone(exe, folder, "--seconds", "8")
    try:
        phone = Phone(link)
        assert phone.join() == 200
        while "Wii U: ready" not in "".join(said) and process.poll() is None:
            time.sleep(0.01)
        start = time.monotonic() - 0.3

        def until(when, **held):
            """Holds this until then, and for a moment even if it is late."""
            when = max(start + when, time.monotonic() + 0.08)
            while time.monotonic() < when:
                assert phone.hold(**held) == 204
                time.sleep(0.03)

        def finger(place):
            return {"touch": (round(place[0] * 4095), round((1 - place[1]) * 4095))}
        until(0.9), until(1.0, buttons=HOME), until(1.8), until(2.1, **finger(SCREENS)), until(3.0), until(3.3, **finger(LAYOUT_TV)), until(3.8), until(3.9, buttons=B), until(4.6), until(4.7, buttons=HOME)
        until(6.6)
        assert process.wait(30) == 0, "".join(said)
    finally:
        if process.poll() is None:
            process.terminate()
            # A busy disk may take long to keep the save.
            process.wait(60)
    text = "".join(said)
    told = words(text)
    print("phone", {word: round(cycle / HZ, 2) for word, cycle in told.items()}, text.strip().splitlines()[-1])
    assert told["open"] == told["still"] < 1.6 * HZ and HZ < told["on"] - told["still"] < 2 * HZ, text
    _, _, pixel = picture(after)
    assert near(pixel(0.9, 0.9), TV), "the layout stayed"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=ROOT / "target/rewiind")
    parser.add_argument("--pictures", type=Path, help="keep the pictures in this folder")
    options = parser.parse_args()
    exe = options.exe.resolve()
    os.environ.update({"REWIIND_WINDOW_INACTIVE": "1", "REWIIND_SCREENS_SILENT": "1", "REWIIND_SCREENS_ALONE": "1"})
    (ROOT / "target").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as folder:
        folder = Path(folder)
        (folder / "title/code").mkdir(parents=True), (folder / "title/content").mkdir()
        (folder / "title/code/Test.rpx").write_bytes(title(180))
        (folder / "title/code/app.xml").write_text(f"<app><title_id>{ID}</title_id><title_version>0010</title_version></app>")
        (folder / "config.json").write_text("{}"), (folder / "settings.json").write_text("{}")
        shots = (options.pictures or folder / "pictures").resolve()
        shots.mkdir(parents=True, exist_ok=True)
        os.environ.update({"REWIIND_TEST_DIRECTORY": str(folder), "REWIIND_PLAY_STEPS": str(folder / "steps.txt")})
        runs = 1
        text, _ = play(exe, folder, [])
        status, whole = end(text)
        assert status == runs, text
        for layout, points in PLACES.items():
            opened, after = shots / f"{layout}.png", shots / f"{layout}-after.png"
            key = "b" if layout == "beside" else "escape"
            text, told = play(exe, folder, [(0.6, "tell before"), (0.7, f"key {key}"), (1.9, f"picture {opened}"), (2.0, "tell open"), (2.9, "tell still"), (3.0, f"key {key}"),
                                            (3.1, "tell closed"), (3.6, "tell on"), (3.7, f"picture {after}")], "--layout", layout)
            runs += 1
            status, cycles = end(text)
            print(layout, {word: round(cycle / HZ, 2) for word, cycle in told.items()}, text.strip().splitlines()[-1])
            assert status == runs, text
            # It stands still, and then goes on at its own speed until it has shown as many pictures as without the screen.
            assert told["open"] == told["still"] and told["before"] < told["open"] < told["before"] + 0.4 * HZ, told
            assert told["closed"] - told["still"] < 0.2 * HZ and 0.3 * HZ < told["on"] - told["closed"] < 0.65 * HZ, told
            assert abs(cycles - whole) < 0.05 * HZ, (cycles, whole)
            assert int(re.search(r"(\d+) gaps", text)[1]) <= 6, text
            _, _, pixel = plain = picture(after)
            for x, y, colour in points:
                assert near(pixel(x, y), colour), (layout, x, y, pixel(x, y))
            assert differs(picture(opened), plain) > 0.5, layout
            if layout == "windows":
                beside, later = (path.with_name(path.stem + "-gamepad.png") for path in (opened, after))
                assert differs(picture(beside), picture(later)) == 0 and near(picture(beside)[2](0.5, 0.5), PAD)
        # The title counts its starts in its save.
        assert choose(exe, folder, shots) == runs + 2
        (folder / "title/code/Test.rpx").write_bytes(title(600))
        by_phone(exe, folder, shots)
    print("The HOME screen opens over each layout, and the title stands still under it")


if __name__ == "__main__":
    sys.exit(main())
