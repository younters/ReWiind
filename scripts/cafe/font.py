#!/usr/bin/env python3
"""font.py HACK.ttf [FONT.blood]: the stand-in for the Wii U system font. Titles write the console's buttons as private-use
characters, which no ordinary font has. This adds drawings of them to Hack Regular 3.003, gives the result its own name as the
Bitstream Vera license asks, and writes blood/pkg/cafe/platform/font.blood (or FONT.blood). Needs fontTools."""
import base64, io, math, os, sys, zlib
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont

NAME = "Rewiind Shared"
MIDDLE = 700          # height of the capital letters' middle, in 2048ths of the size
font = TTFont(sys.argv[1], recalcTimestamp=False)
letters, glyphs = font.getBestCmap(), font.getGlyphSet()


def polygon(pen, points, hole=False):
    turn = sum(a[0] * b[1] - b[0] * a[1] for a, b in zip(points, points[1:] + points[:1]))
    if (turn < 0) == hole: points = points[::-1]        # outlines run clockwise, holes the other way
    pen.moveTo(points[0]); [pen.lineTo(p) for p in points[1:]]; pen.closePath()


def rounded(pen, x, y, w, h, r, hole=False):
    """A rectangle around (x, y) with corners of radius r; quarter circles in two quadratic curves each."""
    out = []
    for cx, cy, start in ((x + w - r, y + h - r, 0), (x - w + r, y + h - r, 90), (x - w + r, y - h + r, 180), (x + w - r, y - h + r, 270)):
        for i in range(3): out.append((cx, cy, start + 45 * i))
    at = lambda cx, cy, a, k=1: (round(cx + r * k * math.cos(math.radians(a))), round(cy + r * k * math.sin(math.radians(a))))
    steps = [("line", at(*out[0]))]
    for i in range(12):
        cx, cy, a = out[i]
        if i % 3 < 2: steps.append(("curve", at(cx, cy, a + 22.5, 1 / math.cos(math.radians(22.5))), at(cx, cy, a + 45)))
        else: steps.append(("line", at(*out[(i + 1) % 12])))
    if hole: pen.moveTo(steps[0][1]); [pen.lineTo(s[1]) if s[0] == "line" else pen.qCurveTo(s[1], s[2]) for s in steps[1:]]
    else:
        ends = [s[-1] for s in steps]; pen.moveTo(ends[-1])
        for i in range(len(steps) - 1, 0, -1):
            pen.lineTo(ends[i - 1]) if steps[i][0] == "line" else pen.qCurveTo(steps[i][1], ends[i - 1])
    pen.closePath()


def text(pen, words, x, y, size, hole):
    """Letters from the font itself around (x, y); a hole is the mirror of their winding, by writing each outline backwards."""
    from fontTools.pens.reverseContourPen import ReverseContourPen
    from fontTools.pens.boundsPen import BoundsPen
    pace = 1000
    for i, c in enumerate(words):
        g = glyphs[letters[ord(c)]]; b = BoundsPen(glyphs); g.draw(b); x0, y0, x1, y1 = b.bounds
        left = x + size * (pace * (i - (len(words) - 1) / 2) - (x0 + x1) / 2)
        g.draw(TransformPen(ReverseContourPen(pen) if hole else pen, (size, 0, 0, size, left, y - size * (y0 + y1) / 2)))


def cross(pen, x, y, long, half, hole=False):
    polygon(pen, [(x + a, y + b) for a, b in ((-half, long), (half, long), (half, half), (long, half), (long, -half), (half, -half),
        (half, -long), (-half, -long), (-half, -half), (-long, -half), (-long, half), (-half, half))], hole)


def button(words):
    def draw(pen): rounded(pen, 820, MIDDLE, 730, 730, 730); text(pen, words, 820, MIDDLE, .68, True)
    return 1640, draw


def shoulder(words, wide=640):
    def draw(pen): rounded(pen, wide + 90, MIDDLE, wide, 560, 230); text(pen, words, wide + 90, MIDDLE, .62, True)
    return 2 * wide + 180, draw


def sign(plus):
    def draw(pen):
        rounded(pen, 820, MIDDLE, 730, 730, 730)
        cross(pen, 820, MIDDLE, 420, 95, True) if plus else rounded(pen, 820, MIDDLE, 420, 95, 10, True)
    return 1640, draw


def house(pen):
    rounded(pen, 820, MIDDLE, 730, 730, 730)
    polygon(pen, [(820, MIDDLE + 470), (1290, MIDDLE + 40), (1140, MIDDLE + 40), (1140, MIDDLE - 370), (920, MIDDLE - 370), (920, MIDDLE - 90),
        (720, MIDDLE - 90), (720, MIDDLE - 370), (500, MIDDLE - 370), (500, MIDDLE + 40), (350, MIDDLE + 40)], True)


def directions(which):
    """The directional pad, with an arrow cut out of each of the arms that `which` names."""
    def draw(pen):
        cross(pen, 820, MIDDLE, 730, 270)
        for dx, dy in ({"u": (0, 1), "d": (0, -1), "l": (-1, 0), "r": (1, 0)}[c] for c in which):
            polygon(pen, [(820 + dx * a - dy * b, MIDDLE + dy * a + dx * b) for a, b in ((640, 0), (360, 190), (360, -190))], True)
    return 1640, draw


def raised(words):
    return 620 * len(words) + 60, lambda pen: text(pen, words, 310 * len(words) + 30, 1130, .6, False)


SYMBOLS = {
    # Wii U GamePad
    0xE000: button("A"), 0xE001: button("B"), 0xE002: button("X"), 0xE003: button("Y"), 0xE085: shoulder("ZL", 900), 0xE086: shoulder("ZR", 900),
    # Wii Remote and Nunchuk
    0xE041: directions(""), 0xE042: button("A"), 0xE043: button("B"), 0xE044: (1640, house), 0xE045: sign(True), 0xE046: sign(False),
    0xE047: button("1"), 0xE048: button("2"), 0xE04A: button("C"), 0xE04B: shoulder("Z"),
    # raised endings of French numbers
    0xE068: raised("er"), 0xE069: raised("re"), 0xE06A: raised("e"),
    # arms of the directional pad
    0xE079: directions("u"), 0xE07A: directions("d"), 0xE07B: directions("l"), 0xE07C: directions("r"), 0xE07D: directions("ud"), 0xE07E: directions("lr"),
}
drawn = {}
for code, (width, draw) in SYMBOLS.items():
    pen = TTGlyphPen(None); draw(pen); drawn[code] = (width, pen.glyph())
order = font.getGlyphOrder()
for code, (width, glyph) in drawn.items():
    name = f"uni{code:04X}"; order.append(name); font["glyf"].glyphs[name] = glyph; glyph.recalcBounds(font["glyf"])
    font["hmtx"][name] = (width, glyph.xMin)
    for table in font["cmap"].tables: table.cmap[code] = name
# full-width letters, digits and space, which titles use for numbers, look like the ordinary ones
for table in font["cmap"].tables:
    if table.format in (4, 12): table.cmap.update({0x3000: letters[0x20], **{code + 0xFEE0: letters[code] for code in range(0x21, 0x7F)}})
font.setGlyphOrder(order); font["glyf"].glyphOrder = order
for n in font["name"].names:
    if n.nameID in (1, 3, 4, 6): n.string = NAME.replace(" ", "") if n.nameID == 6 else NAME
del font["DSIG"], font["TTFA"]                          # a signature of the unchanged file, and its hinting notes
out = io.BytesIO(); font.save(out); data = out.getvalue()
if len(sys.argv) > 2 and sys.argv[2].endswith(".ttf"): open(sys.argv[2], "wb").write(data); sys.exit()
target = sys.argv[2] if len(sys.argv) > 2 else os.path.join(os.path.dirname(__file__), "../../blood/pkg/cafe/platform/font.blood")
lines = open(target).read().split("\n")
for i, l in enumerate(lines):
    if l.startswith("const FONT_SIZE"): lines[i] = f"const FONT_SIZE: u64 = {len(data)}"
    if l.startswith("const SHARED"): lines[i] = f'const SHARED: str = "{base64.b64encode(zlib.compress(data, 9)).decode()}"'
open(target, "w").write("\n".join(lines)); print(len(data))
