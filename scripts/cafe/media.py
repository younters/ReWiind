"""Compare the audio, compression and video services with the reference build on synthetic programs."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import random
import shutil
import struct
import subprocess
import tempfile
import time
import zlib

from check import ENTRY, ROOT, differ, module, words

DATA = 0x10000000
RESULTS = DATA + 0x100
FRAME = 186469


class Program:
    """Guest code that calls services, keeps every result and returns a digest of its memory."""

    def __init__(self, room=0x40000):
        self.room = room
        self.code, self.imports, self.stubs = [], [], {}
        self.data = bytearray()
        self.callbacks = {}
        self.results = 0

    def emit(self, *code):
        self.code += code

    def load(self, register, value):
        value &= 0xFFFFFFFF
        self.emit(0x3C000000 | register << 21 | value >> 16, 0x60000000 | register << 21 | register << 16 | value & 0xFFFF)

    def put(self, at, data):
        """Set initial bytes at an address."""
        at -= DATA
        self.data.extend(bytes(max(0, at + len(data) - len(self.data))))
        self.data[at:at + len(data)] = data

    def callback(self, name, *code):
        """Guest code that a service calls. A string in it is a tail call or a call with a bit set."""
        self.callbacks[name] = code
        return name

    def call(self, name, *args, keep=True, floats=()):
        for i, value in enumerate(args):
            if i >= 8:
                self.argument(0, value)
                self.emit(0x90010000 | 8 + 4 * (i - 8))
            else:
                self.argument(3 + i, value)
        for i, value in enumerate(floats):
            at = RESULTS - 0x80 + 8 * i
            self.put(at, struct.pack(">d", value))
            self.load(12, at)
            self.emit(0xC80C0000 | i + 1 << 21)
        self.emit((name, 1))
        if keep:
            self.emit(0x907F0000 | self.results * 4)
            self.results += 1

    def argument(self, register, value):
        if isinstance(value, str):
            self.emit((value, "high", register), (value, "low", register))
        elif isinstance(value, Result):
            self.emit(0x80000000 | register << 21 | 31 << 16 | value.index * 4)
            if value.offset:
                self.emit(0x38000000 | register << 21 | register << 16 | value.offset & 0xFFFF)
        else:
            self.load(register, value)

    def result(self, offset=0, back=1):
        """The result of an earlier call, as an argument."""
        return Result(self.results - back, offset)

    def poke(self, at, value):
        self.argument(4, at)
        self.argument(3, value)
        self.emit(0x90640000)

    def digest(self, at, size):
        """Mix aligned memory into the exit status."""
        self.argument(4, at)
        self.load(5, size // 4)
        self.emit(0x7CA903A6, 0x3884FFFC, 0x84C40004, 0x57DE283E, 0x7FDE3278, 0x1FDE001F, 0x42000000 | -16 & 0xFFFC)

    def sleep(self, ticks):
        self.call("OSSleepTicks", 0, ticks, keep=False)

    def build(self):
        body = [0x7FA802A6, 0x9421FF80, 0x3FE00000 | RESULTS >> 16, 0x63FF0000 | RESULTS & 0xFFFF, 0x3BC00000, *self.code]
        self.code = body
        self.digest(RESULTS, max(4, self.results * 4))
        body += [0x7FC3F378, 0x38210080, 0x7FA803A6, 0x4E800020]
        places, code, stubs = {}, [], []
        for name, lines in self.callbacks.items():
            places[name] = len(code)
            code += lines
        start = len(code)
        code += body
        names = [w[0] for w in code if isinstance(w, tuple) and w[0] not in places]
        imports = []
        for name in dict.fromkeys(names):
            places[name] = len(code)
            imports.append((f"{owner(name)}:{name}", len(code)))
            code.append(0x48000000)
        for i, w in enumerate(code):
            if not isinstance(w, tuple):
                continue
            at = ENTRY + 4 * places[w[0]]
            if w[1] == "high":
                code[i] = 0x3C000000 | w[2] << 21 | at >> 16
            elif w[1] == "low":
                code[i] = 0x60000000 | w[2] << 21 | w[2] << 16 | at & 0xFFFF
            else:
                code[i] = 0x48000000 | 4 * (places[w[0]] - i) & 0x3FFFFFC | w[1]
        return module(code, imports=imports, entry=ENTRY + 4 * start, payload=bytes(self.data).ljust(self.room, b"\0"))


class Result:
    def __init__(self, index, offset):
        self.index, self.offset = index, offset


def owner(symbol):
    for prefix, library in (("AXFX", "snd_user"), ("MIX", "snd_user"), ("AX", "snd_core"), ("AI", "snd_core"),
                            ("DRCVS", "snd_core"), ("H264", "h264")):
        if symbol.startswith(prefix):
            return library
    return "zlib125" if symbol in ZLIB else "coreinit"


ZLIB = {"adler32", "crc32", "compress", "deflate", "deflateBound", "deflateEnd", "deflateInit2_", "deflateInit_", "deflateReset",
        "inflate", "inflateEnd", "inflateInit2_", "inflateInit_", "inflateReset", "inflateReset2", "uncompress"}


def halves(*values):
    return struct.pack(f">{len(values)}H", *(v & 0xFFFF for v in values))


SOURCE, OFFSETS, SENDS, BLOCK, AREA = DATA + 0x6000, DATA + 0x7000, DATA + 0x7800, DATA + 0x7900, DATA + 0x10000
RATE = DATA + 0x7F00
STATE = DATA + 0x7F40
STEREO = words(0x80000000, 0x40000000, 0x20000000, 0x10000000, 0x60000100, 0x4000FF80, 0, 0, 0x30000000, 0, 0, 0,
               0x20000000, 0, 0, 0, 0x10000000, 0, 0, 0, 0x08000000, 0, 0, 0)
DUMP = 0x4E800020


def tone(rng, count):
    return b"".join(halves(rng.randrange(-30000, 30000)) for _ in range(count))


def voice(p, rng, fmt=10, loop=True, end=700, at=SOURCE):
    """Start one voice, and return the address argument that names it."""
    p.call("AXAcquireVoice", 15, 0, 0)
    v = Result(p.results - 1, 0)
    slot = OFFSETS + 32 * (p.results % 60)
    low = 2 if fmt == 0 else 0
    p.put(slot, words(fmt << 16 | loop, 16 + low if loop else low, end | low, low, at))
    p.call("AXSetVoiceOffsets", v, slot)
    return v


def audio_cases(seed):
    rng = random.Random(seed)
    # Voices of every format and conversion kind on every device, over several frames.
    for kind in range(5):
        for fmt in (0, 10, 25):
            p = Program()
            p.put(SOURCE, bytes(b & 0x3F if fmt == 0 and i % 8 == 0 else b for i, b in enumerate(tone(rng, 1000))))
            p.put(SENDS, STEREO)
            p.call("AXInit")
            p.call("AXInitProfile", DATA + 0x3000, 8)
            for n in range(3):
                v = voice(p, rng, fmt, n != 1, 500 + 16 * n)
                block = BLOCK + 0x40 * n
                p.put(block, b"".join(halves(rng.randrange(-2048, 2048)) for _ in range(16)) + halves(0, 0x12, 100, -100))
                p.call("AXSetVoiceAdpcm", v, block)
                p.call("AXSetVoiceAdpcmLoop", v, block + 0x22)
                p.call("AXSetVoiceType", v, n & 1)
                p.call("AXSetVoiceSrcType", v, kind)
                p.call("AXSetVoiceSrcRatio", v, floats=(rng.choice((0.4, 1.0, 1.37, 2.5, 8.0)),))
                p.put(BLOCK + 0x200 + 4 * n, words(0x60000000 | rng.randrange(0x10000)))
                p.call("AXSetVoiceVe", v, BLOCK + 0x200 + 4 * n)
                for d, i in ((0, 0), (1, 0), (1, 1), (2, n)):
                    p.call("AXSetVoiceDeviceMix", v, d, i, SENDS)
                p.call("AXSetVoiceRmtOn", v, 1)
                p.put(BLOCK + 0x300, halves(1, 50, 17256, 15512, 1, 5, 6, 7, 8, 9000, 4000, 2000, 3000, -1000))
                p.call("AXSetVoiceLpf", v, BLOCK + 0x300)
                p.call("AXSetVoiceBiquad", v, BLOCK + 0x308)
                p.call("AXSetVoiceRmtIIR", v, 1 + n % 2, BLOCK + 0x300 + 8 * (n % 2))
                p.call("AXSetVoiceState", v, 1)
            p.call("AXSetDeviceLinearUpsampler", 0, 0, 1)
            p.call("AXSetDeviceUpsampleStage", 1, kind & 1)
            p.call("AXSetDeviceCompressor", 0, 1)
            for _ in range(4):
                p.sleep(FRAME)
                for d in range(3):
                    p.call("AXGetDeviceFinalOutput", d, AREA, 2000, AREA - 32)
                    p.digest(AREA - 32, 1200)
                p.call("AXRmtGetSamples", 1, AREA, 18)
                p.digest(AREA, 36)
                p.digest(v, 0x58)
            p.digest(DATA + 0x3000, 128)
            for n in range(3):
                p.call("AXGetVoiceLoopCount", v)
                p.call("AXIsVoiceRunning", v)
            p.call("AXRmtAdvancePtr", 7)
            p.call("AXRmtGetSamplesLeft")
            yield f"voices {fmt}/{kind}", p
    # Listeners, effects on a mix and an edited final mix.
    edit = (0x80830000, 0x80840000, 0x80A40004, 0x7CA50E70, 0x90A40004, 0x90A40240, DUMP)
    for late in (0, 1):
        p = Program()
        p.put(SOURCE, tone(rng, 1000))
        p.put(SENDS, STEREO)
        count = lambda n: (0x3C801000, 0x80A40080, 0x1CA5000A, 0x38A50000 | n, 0x90A40080, DUMP)
        for n in range(4):
            p.callback(f"tick{n}", *count(n + 1))
        p.callback("aux", 0x80830000, 0x80A40000, 0x38A50064, 0x90A40000, 0x90A40010, *count(5))
        p.callback("final", *edit)
        p.callback("mono", 0x38800001, 0xB083000A, *edit)
        p.call("AXInit")
        p.call("AXRegisterCallback", "tick0")
        p.call("AXRegisterAppFrameCallback", "tick1")
        p.call("AXRegisterAppFrameCallback", "tick2")
        p.call("AXRegisterAppFrameCallback", "tick1")
        p.call("AXRegisterExceedCallback", "tick3")
        p.call("AXRegisterAuxCallback", 0, 0, 1, "aux", 5)
        p.call("AXRegisterAuxCallback", 1, 1, 2, "aux", 6)
        p.call("AXSetAuxReturnVolume", 0, 0, 1, 0x9000)
        p.call("AXRegisterDeviceFinalMixCallback", 0, "mono" if late else "final")
        p.call("AXRegisterDeviceFinalMixCallback", 1, "final")
        p.call("AXRegisterDeviceFinalMixCallback", 2, "final")
        p.call("AXSetDeviceUpsampleStage", 0, late)
        for n in range(4):
            v = voice(p, rng)
            p.call("AXSetVoiceDeviceMix", v, n % 3, 0, SENDS)
            p.call("AXSetVoiceState", v, 1)
        for n in range(5):
            p.sleep(FRAME * (1 + n % 2))
            for d in range(3):
                p.call("AXGetDeviceFinalOutput", d, AREA, 2000, AREA - 32)
                p.digest(AREA - 32, 1200)
            p.digest(DATA + 0x80, 4)
        p.call("AXDeregisterAppFrameCallback", "tick1")
        p.call("AXUserBegin")
        p.sleep(FRAME * 5)
        p.call("AXUserEnd")
        p.sleep(FRAME * 3)
        p.digest(DATA + 0x80, 4)
        p.call("AXQuit")
        yield f"callbacks {late}", p
    # Displaced voices, protection and reuse.
    p = Program()
    p.callback("lost", 0x3CC01000, 0x90660084, 0x90860088, 0x90A6008C, DUMP)
    p.call("AXInit")
    for n in range(97):
        p.call("AXAcquireVoiceEx" if n % 3 else "AXAcquireVoice", 1 + n % 5, "lost" if n % 2 else 0, n)
    p.call("AXFreeVoice", p.result(back=40))
    for n in range(6):
        p.call("AXAcquireVoice", 3 + n % 2, "lost", 7)
        p.digest(DATA + 0x84, 12)
    p.digest(0x01560000, 0x58 * 96)
    yield "voice pool", p
    # The surround fold, with values that need exact sums.
    for n in range(4):
        p = Program()
        table, planes = AREA, AREA + 0x100
        p.put(AREA - 0x20, words(table, 4 << 16 | 144, 2 << 16 | 4))
        p.put(table, words(*(planes + 0x240 * i for i in range(8))))
        p.put(planes, b"".join(words(rng.choice((rng.getrandbits(32), rng.randrange(60000), 0))) for _ in range(144 * 8)))
        p.call("AXInit")
        p.call("AXSetDRCVSMode", 1)
        p.call("AXSetDRCVSLC", n & 1)
        p.call("AXSetDRCVSSurroundLevelGain", rng.randrange(4))
        p.call("DRCVS_SetOutputMode", n % 3)
        for bank in range(2):
            p.call("AXSetDRCVSDownmixBalance", bank, floats=(rng.uniform(-1, 1),))
            p.call("AXSetDRCVSOutputGain", bank, floats=(rng.uniform(0, 4) if n else 1.0,))
            p.call("AXSetDRCVSSurroundDepth", bank, floats=(rng.choice((1e-41, rng.random())),))
            p.call("AXSetDRCVSSpeakerPosition", bank, rng.randrange(3))
        p.call("DRCVS_Process", AREA - 0x20)
        p.digest(AREA - 0x20, 0x20 + 0x100 + 0x240 * 8)
        yield f"surround {n}", p
    # Bulk ADPCM conversion.
    p = Program()
    p.put(SOURCE, tone(rng, 100) + halves(*range(-40, 41, 3)) + tone(rng, 700))
    p.call("AXGetAdpcmOutputSize", 800)
    p.call("AXGetAdpcmData", SOURCE, 799, AREA, AREA + 0x100, AREA + 0x40)
    p.digest(AREA, 0x400)
    p.call("AXDecodeAdpcmData", AREA + 0x100, AREA + 0x40, 799, AREA + 0x1000)
    p.digest(AREA + 0x1000, 1600)
    p.call("AXDecodeAdpcmData", AREA + 0x100, AREA + 0x40, 801, AREA + 0x1000)
    for f in (0, 1, 123, 4000, 9999, 16000, 1 << 31):
        p.call("AXComputeLpfCoefs", f, AREA, AREA + 2)
        p.digest(AREA, 4)
    yield "codec", p
    # Staged mixer settings.
    p = Program()
    p.put(BLOCK, halves(-30, -100, -960, 40, 90, -25, -12))
    p.call("AXInit")
    p.call("MIXInit")
    p.call("AXAcquireVoice", 5, 0, 0)
    v = Result(p.results - 1, 0)
    p.put(SOURCE, tone(rng, 1000))
    p.put(OFFSETS, words(10 << 16 | 1, 0, 800, 0, SOURCE))
    p.call("AXSetVoiceOffsets", v, OFFSETS)
    p.call("AXSetVoiceState", v, 1)
    p.call("MIXInitChannel", v, 0, -10, -20, -30, -40, 30, 100, -5)
    p.call("MIXDRCInitChannel", v, 0x10, -50, 80, -9)
    p.call("MIXInitDeviceControl", v, 1, 1, BLOCK, 2)
    p.call("MIXSetDeviceFader", v, 2, 3, -15)
    p.call("MIXSetDeviceAux", v, 1, 1, 2, -17)
    for mode in range(5):
        p.call("MIXSetSoundMode", mode)
        p.call("MIXSetInput", v, -8 * mode)
        p.call("MIXUpdateSettings")
        p.sleep(FRAME)
        for d in range(2):
            p.call("AXGetDeviceFinalOutput", d, AREA, 2000, AREA - 32)
            p.digest(AREA - 32, 1200)
    p.call("MIXReleaseChannel", v)
    p.call("MIXQuit")
    yield "mixer", p
    # Every effect, with guest allocation hooks. The second pass replaces or retunes them.
    f32 = lambda v: struct.unpack(">I", struct.pack(">f", v))[0]
    records = {
        "Delay": (0x58, 0x38, [f32(100), f32(33.3), f32(-0.4), f32(0.3)], [f32(120), f32(20), f32(0.6), f32(0.1)]),
        "Chorus": (0xA0, 0x80, [f32(20), f32(0.8), f32(5), f32(0.5)], [f32(10), f32(1), f32(9), f32(-0.5)]),
        "ReverbStd": (0xE8, 0xB4, [2, f32(0.05), f32(0.01), 3, f32(2.5), f32(0.4), f32(0.3), 0, 0, f32(0.9), f32(0.8)],
                      [1, f32(0.05), f32(0.02), 1, f32(1.5), f32(0.2), f32(0.6), 0, 0, f32(1.9), f32(0.3)]),
        "ReverbHi": (0x148, 0x110, [0, f32(0.02), f32(0), 0, f32(3), f32(0.4), f32(0.3), f32(0.2), 0, f32(0.9), f32(0.8)],
                     [0, f32(0.03), f32(0), 5, f32(3), f32(0.4), f32(0.3), f32(0.7), 0, f32(0.9), f32(0.8)]),
    }
    for name, (size, start, first, second) in records.items():
        p = Program(0xC0000)
        # Hand out one of two areas in turn.
        p.callback("alloc", 0x3C801000, 0x80A40090, 0x68A50001, 0x90A40090, 0x90640094, 0x3C601004, 0x2C050000, 0x41820008, 0x3C601008, DUMP)
        p.callback("free", 0x3C801000, 0x90640098, DUMP)
        obj, bus = DATA + 0x8000, DATA + 0x8400

        def settings(values, send):
            buses = obj + size - 16
            fields = dict(zip(range(start, start + 4 * len(values), 4), values))
            if name.startswith("Reverb"):
                fields = {k: v for k, v in fields.items() if k < start + (32 if name.endswith("Hi") else 28)}
                fields.update({size - 24: values[9], size - 20: values[10]})
            fields.update({size - 16: 0, size - 12: send, size - 8: f32(0.9), size - 4: f32(0.7)})
            for k, v in fields.items():
                p.poke(obj + k, v)

        p.put(bus, words(*(AREA + 0x180 * i for i in range(6))))
        p.put(AREA, b"".join(words(rng.randrange(-30000, 30000) & 0xFFFFFFFF) for _ in range(96 * 3)))
        p.call("AXFXSetHooks", "alloc", "free")
        settings(first, bus + 12)
        p.call(f"AXFX{name}ExpGetMemSize", obj)
        p.call(f"AXFX{name}ExpInit", obj)
        for n in range(24):
            if n == 10:
                settings(second, 0)
                p.call(f"AXFX{name}ExpSettingsUpdate", obj)
            if n == 16 and name != "Chorus":
                p.call(f"AXFX{name}ExpSettings", obj)
            p.call(f"AXFX{name}ExpCallback", bus, obj, 0)
            p.digest(AREA, 0x180 * 6)
            p.digest(obj, size)
            p.digest(DATA + 0x90, 12)
        p.digest(DATA + 0x40000, 0x4000)
        p.call(f"AXFX{name}ExpShutdown", obj)
        p.digest(DATA + 0x90, 12)
        yield f"effect {name}", p


def audio_faults(seed):
    """Short programs that end in a refusal, or that reach far corners by chance."""
    rng = random.Random(seed)
    names = ["AXFreeVoice", "AXSetVoicePriority", "AXSetVoiceMixerSelect", "AXSetVoiceType", "AXSetVoiceState", "AXVoiceBegin",
             "AXVoiceEnd", "AXSetVoiceOffsets", "AXGetVoiceOffsets", "AXSetVoiceSamplesAddr", "AXSetVoiceCurrentOffset",
             "AXGetVoiceCurrentOffsetEx", "AXSetVoiceEndOffsetEx", "AXSetVoiceLoopOffsetEx", "AXSetVoiceLoop", "AXSetVoiceAdpcm",
             "AXSetVoiceAdpcmLoop", "AXSetVoiceSrc", "AXSetVoiceSrcType", "AXSetVoiceVe", "AXSetVoiceDeviceMix", "AXSetVoiceRmtOn",
             "AXSetVoiceLpf", "AXSetVoiceLpfCoefs", "AXSetVoiceBiquad", "AXSetVoiceBiquadCoefs", "AXSetVoiceRmtIIR",
             "AXSetVoiceRmtIIRCoefs", "MIXInitInputControl", "MIXAssignChannel", "MIXSetInput", "MIXSetDeviceFader", "MIXSetDeviceAux",
             "MIXInitChannel", "MIXDRCInitChannel", "MIXInitDeviceControl"]
    others = ["AXGetDeviceMode", "AXGetDeviceUpsampleStage", "AXSetDeviceUpsampleStage", "AXSetDeviceLinearUpsampler",
              "AXSetDeviceVolume", "AXSetAuxReturnVolume", "AXRegisterAuxCallback", "AXGetAuxCallback", "AXGetDeviceFinalOutput",
              "AXRegisterDeviceFinalMixCallback", "AXRmtGetSamples", "AXRmtAdvancePtr", "AXRegisterAppFrameCallback", "AXInitProfile",
              "AXGetSwapProfile", "AXComputeLpfCoefs", "AXGetAdpcmData", "AXDecodeAdpcmData", "DRCVS_Process", "AXAcquireVoice",
              "AXPrepareEfxData", "AXFXSetHooks", "AXFXGetHooks", "AXFXDelayExpSettings", "AXFXDelayExpCallback", "AXFXReverbHiExpSettingsUpdate",
              "AXFXChorusExpShutdown", "AXSetDefaultMixerSelect", "MIXSetSoundMode", "MIXUpdateSettings", "AXRegisterCallback"]
    pointers = ("Offsets", "Addr", "OffsetEx", "Adpcm", "AdpcmLoop", "Src", "Ve", "Lpf", "Biquad")
    simple = (0, 1, 2, 3, 4, 7, 16, 0xFFFF, 0x10000, 0xFFFFFFFF)
    for n in range(600):
        p = Program()
        p.put(SOURCE, bytes(b & 0x3F if i % 8 == 0 else b for i, b in enumerate(rng.randbytes(2000))))
        p.put(SENDS, STEREO)
        p.put(BLOCK, words(10 << 16 | 1, 0, 100, 5, SOURCE, 0x00010002, 0x00030004) + rng.randbytes(64))
        p.put(STATE, words(*(0x00230000 * (i % 3) | 0x0035 for i in range(10))))
        p.put(RATE, words(7 << 16 | 0x1234, 0x8000 << 16 | 0xFFF0, 0x00100020, 0x00300000))
        p.call("AXInit")
        p.call("MIXInit")
        v = voice(p, rng, rng.choice((0, 10, 25)))
        p.call("AXSetVoiceDeviceMix", v, 0, 0, SENDS)
        p.call("AXSetVoiceState", v, 1)
        places = (SOURCE, SOURCE + 1, SOURCE + 8, BLOCK, BLOCK + 2, AREA, AREA + 4, OFFSETS, 0x01560000, DATA + 0x3E000, ENTRY)
        for _ in range(rng.randrange(2, 12)):
            name = rng.choice(names if rng.random() < 0.6 else others)
            if name in ("AXSetVoiceEndOffsetEx", "AXSetVoiceLoopOffsetEx"):
                name = "AXGetVoiceOffsets"  # The reference refuses positions beyond the end.
            args = [rng.choice(simple if rng.random() < 0.65 else places) for _ in range(9)]
            if name in names and rng.random() < 0.97:
                args[0] = v
                if rng.random() < 0.9:
                    args[1] = rng.choice(places[:8:2]) if name.endswith(pointers) else rng.choice((0, 1, 1, 2, 40))
                    args[2:4] = rng.choice((0, 1)), rng.choice((BLOCK, SENDS))
            if name == "MIXInitInputControl":
                args[2] = 0 if args[2] in (0, BLOCK) else 9  # The reference mutes with bit 0.
            if name == "AXSetVoiceSrc" and args[1] in places:
                args[1] = RATE  # The reference refuses rates above eight.
            if name in ("AXSetVoiceAdpcm", "AXSetVoiceAdpcmLoop") and args[1] in (SOURCE, SOURCE + 8, BLOCK, BLOCK + 2, AREA, AREA + 4, OFFSETS):
                args[1] = STATE  # The reference refuses headers that the decoder has no bits for.
            p.call(name, *args)
            if rng.random() < 0.3:
                p.sleep(FRAME)
                p.digest(v, 0x58)
        yield f"random {n}", p


def heap_cases(seed):
    """Effects whose work area comes from the default heap. These need the runtime provider's heaps."""
    for name, size in (("Delay", 0x58), ("Chorus", 0xA0), ("ReverbStd", 0xE8), ("ReverbHi", 0x148)):
        p = Program()
        p.put(BLOCK, bytes(size))
        p.put(BLOCK + 0x200, words(*(AREA + 0x180 * i for i in range(3))))
        p.put(AREA, words(*range(0, 288000, 1000)))
        p.call(f"AXFX{name}ExpInit", BLOCK)
        p.call(f"AXFX{name}ExpCallback", BLOCK + 0x200, BLOCK)
        p.call(f"AXFX{name}ExpInit", BLOCK)
        p.call(f"AXFX{name}ExpShutdown", BLOCK)
        p.digest(BLOCK, size)
        p.digest(AREA, 0x480)
        yield f"heap {name}", p
    p = Program(0x80000)
    p.put(AREA, sample(random.Random(seed), 60000))
    p.poke(BLOCK, 0x20000)
    p.call("compress", PACKED, BLOCK, AREA, 60000)
    p.digest(PACKED, 0x20000)
    p.call("uncompress", DATA + 0x20000, BLOCK, PACKED, 0x20000)
    p.digest(DATA + 0x20000, 0x20000)
    yield "heap compress", p


STREAM, STREAM2, VERSION, OPAQUE, PACKED, STORAGE = (DATA + 0x2000, DATA + 0x2100, DATA + 0x2200, DATA + 0x2300,
                                                      DATA + 0x40000, DATA + 0x60000)


def sample(rng, size):
    """Text, runs, noise and repeated records, so every kind of match and block appears."""
    out = bytearray()
    words_ = [bytes(rng.choices(b"abcdefghijklmnop", k=rng.randrange(2, 9))) for _ in range(40)]
    record = rng.randbytes(70)
    while len(out) < size:
        kind = rng.randrange(5)
        if kind < 2:
            out += b" ".join(rng.choices(words_, k=rng.randrange(5, 80)))
        elif kind == 2:
            out += bytes([rng.randrange(256)]) * rng.randrange(1, 700)
        elif kind == 3:
            out += rng.randbytes(rng.randrange(1, 300))
        else:
            out += record + bytes([rng.randrange(256)])
    return bytes(out[:size])


def streams(room=0xE0000):
    """A program with a guest allocator that hands out storage in order."""
    p = Program(room)
    p.put(VERSION, b"1.2.5\0")
    p.put(OPAQUE, words(STORAGE))
    p.callback("zalloc", 0x80C30000, 0x7CE62A14, 0x90E30000, 0x7CC33378, DUMP)
    p.callback("zfree", 0x90830004, DUMP)
    for at in (STREAM, STREAM + 0x20, STREAM2):
        p.poke(at + 0x20, "zalloc")
        p.poke(at + 0x24, "zfree")
        p.poke(at + 0x28, OPAQUE)
    return p


def cursors(p, at, *values):
    for offset, value in zip((0, 4, 12, 16), values):
        if value is not None:
            p.poke(at + offset, value)


def pack(rng, data, exact=False):
    """Compress with the host's library, in any wrapper."""
    bits = rng.choice((-15, 15, 31, -9, 12, 25))
    c = zlib.compressobj(rng.randrange(1, 10), 8, bits, rng.randrange(1, 10), rng.randrange(5))
    out = bytearray()
    at = 0
    while at < len(data):
        step = rng.randrange(1, 9000)
        out += c.compress(data[at:at + step])
        at += step
        if rng.random() < 0.3:
            out += c.flush(rng.choice((zlib.Z_SYNC_FLUSH, zlib.Z_FULL_FLUSH, zlib.Z_BLOCK)))
    out += c.flush()
    if bits > 15 and rng.random() < 0.7:
        # Give the gzip header every optional field.
        flags = rng.randrange(1, 32)
        head = bytearray([0x1F, 0x8B, 8, flags, 1, 2, 3, 4, 0, 3])
        if flags & 4:
            head += b"\x05\0extra"
        for flag, name in ((8, b"name\0"), (16, b"comment\0")):
            if flags & flag:
                head += name
        if flags & 2:
            head += struct.pack("<H", (zlib.crc32(head) + (rng.random() < 0.2)) & 0xFFFF)
        out[:10] = head
    return bits, bytes(out)


def compression_cases(seed):
    rng = random.Random(seed)
    for n in range(120):
        # Compress in pieces, and expand the result with the other direction.
        p = streams()
        size = rng.choice((0, 1, 5, 300, 5000, 40000, 70000))
        data = sample(rng, size)
        p.put(AREA, data)
        level, strategy = rng.randrange(-1, 10), rng.randrange(5)
        bits, memory = rng.choice((8, 9, 12, 15, 15, -8, -15, 24, 31)), rng.choice((1, 5, 8, 8, 9))
        p.call("deflateInit2_", STREAM, level, 8, bits, memory, strategy, VERSION, 0x38)
        p.call("deflateBound", STREAM, size)
        cursors(p, STREAM, AREA, 0, PACKED, 0)
        whole = n % 3 == 0
        for step in range(1 if whole else 30):
            take = size if whole else rng.choice((0, 1, 700, 9000, 40000))
            take = min(take, size)
            size -= take
            flush = 4 if whole or size == 0 else rng.choice((0, 0, 0, 1, 2, 3, 5))
            room = 0x1F000 if whole or step > 20 else rng.choice((1, 6, 100, 5000, 20000))
            cursors(p, STREAM, None, take, None, room)
            for _ in range(1 if whole else 1 + (flush != 0)):
                p.call("deflate", STREAM, flush)
                p.digest(STREAM, 0x38)
        p.digest(PACKED, 0x1F000)
        p.call("inflateInit2_", STREAM2, 47 if bits > 0 else -15, VERSION, 0x38)
        cursors(p, STREAM2, PACKED, 0x1F000, AREA, 0x20000)
        p.call("inflate", STREAM2, 0)
        p.digest(STREAM2, 0x38)
        p.digest(AREA, 0x20000)
        p.call("deflateReset", STREAM)
        p.call("deflateEnd", STREAM)
        p.call("inflateEnd", STREAM2)
        p.digest(STREAM, 0x38)
        p.digest(OPAQUE, 8)
        yield f"deflate {n}", p
    for n in range(120):
        # Expand another encoder's data in pieces, sometimes damaged.
        p = streams()
        data = sample(rng, rng.choice((3, 200, 4000, 60000)))
        bits, packed = pack(rng, data)
        packed = bytearray(packed)
        if n % 4 == 0:
            for _ in range(rng.randrange(1, 3)):
                packed[rng.randrange(min(len(packed), rng.choice((20, 100000))))] ^= 1 << rng.randrange(8)
        p.put(PACKED, bytes(packed) + b"tail")
        p.call("inflateInit2_", STREAM, bits + 16 * 2 if bits > 0 and n % 2 and bits < 16 else bits, VERSION, 0x38)
        cursors(p, STREAM, PACKED, 0, AREA, 0)
        left = len(packed) + 4
        for step in range(40):
            take = left if n % 3 == 0 or step > 30 else min(left, rng.choice((0, 1, 2, 30, 4000)))
            room = 70000 if n % 3 == 0 or step > 30 else rng.choice((1, 2, 100, 3000, 33000))
            p.poke(STREAM + 4, take)
            p.poke(STREAM + 16, room)
            p.call("inflate", STREAM, rng.choice((0, 0, 2, 4, 5, 6)))
            p.digest(STREAM, 0x38)
            # The cursor may stop early. Offer only what surely remains.
            left = max(left - take, 0)
            if n % 3 == 0 and step == 5:
                break
        p.digest(AREA, 0x20000)
        p.call("inflateReset2" if n & 1 else "inflateReset", STREAM, 15)
        p.digest(STREAM, 0x38)
        p.call("inflateEnd", STREAM)
        yield f"inflate {n}", p
    names = [n for n in sorted(ZLIB) if "Init" in n] * 4 + sorted(ZLIB) * 2 + ["deflate", "inflate"]
    for n in range(300):
        p = streams(0x1A0000)
        opened, used = 0, []
        p.put(AREA, sample(rng, 4000))
        p.put(PACKED, pack(rng, sample(rng, 3000))[1])
        for _ in range(rng.randrange(3, 14)):
            name, at = rng.choice(names), rng.choice((STREAM, STREAM, STREAM, STREAM2, STREAM + 2, STREAM + 0x20, 0, 0x7000))
            opened += "Init" in name
            # A record in use can start over here. The reference refuses that.
            if opened > 5 or "Init" in name and any(abs(at - o) < 0x38 for o in used):
                continue
            used += [at] * ("Init" in name)
            args = [at, *(rng.choice((0, 1, 4, 6, 8, 9, 15, 31, 47, 64, VERSION, AREA, 0xFFFFFFF0)) for _ in range(7))]
            if "Init" in name and rng.random() < 0.9:
                level = rng.choice((-15, 1, 6, 9, 15, 15, 31))
                args[1:] = {"deflateInit_": (level, VERSION, 0x38), "inflateInit_": (VERSION, 0x38), "inflateInit2_": (level, VERSION, 0x38),
                            "deflateInit2_": (level % 10, 8, level, 8, 0, VERSION, 0x38)}[name]
            elif name in ("adler32", "crc32") and rng.random() < 0.8:
                args = [rng.getrandbits(32), AREA, rng.choice((0, 1, 5000, 100000))]
            elif name in ("deflate", "inflate"):
                args[1] = rng.choice((0, 0, 2, 4, 4, 5, 9))
            if rng.random() < 0.6:
                spots = (AREA, AREA + 100, PACKED, PACKED, 0, STREAM, STORAGE + 8, 0xFFFFFFF0)
                cursors(p, at if at & 3 == 0 and at >= DATA else STREAM, rng.choice(spots), rng.choice((0, 10, 3000, 0x7FFFFFFF)),
                        rng.choice((AREA + 0x8000, AREA + 0x9000, *spots)), rng.choice((0, 7, 10000, 0x100000)))
            if rng.random() < 0.05:
                p.poke(STREAM + 28, rng.choice((1, "zfree", 0x01000004)))
            p.call(name, *args)
            p.digest(STREAM, 0x60)
        p.digest(AREA, 0x10000)
        yield f"misuse {n}", p


WORK, INPUT, IMAGES = DATA + 0x20000, DATA + 0x100000, DATA + 0x200000
BASE = ("--threads", "1", "--no-asm", "--no-progress", "--quiet", "--fps", "30", "--crf", "24", "--keyint", "8", "--no-scenecut")
VIDEO = {
    "baseline": "--profile baseline --ref 1",
    "baseline-refs": "--profile baseline --ref 4 --partitions all --me umh --subme 8",
    "baseline-slices": "--profile baseline --slices 3 --deblock 2:-2",
    "main-cavlc": "--profile main --no-cabac --bframes 2 --weightb --partitions all --ref 3",
    "main-spatial": "--profile main --bframes 3 --direct spatial --partitions all --ref 3 --b-adapt 0",
    "main-temporal": "--profile main --bframes 3 --direct temporal --partitions all --ref 3 --b-adapt 0",
    "main-temporal-cavlc": "--profile main --no-cabac --bframes 3 --direct temporal --partitions all --b-adapt 0",
    "main-pyramid": "--profile main --bframes 3 --b-pyramid normal --b-adapt 0 --ref 4 --direct auto",
    "main-weighted": "--profile main --weightp 2 --ref 4 --bframes 0",
    "main-slices": "--profile main --slices 4 --bframes 2 --direct temporal --b-adapt 0",
    "main-plain": "--profile main --no-deblock --bframes 1 --constrained-intra",
    "main-coarse": "--profile main --crf 45 --bframes 2 --aq-mode 2",
    "main-fine": "--profile main --crf 4 --bframes 2 --partitions all",
    "high": "--profile high --8x8dct --partitions all --bframes 2 --ref 3 --trellis 2 --subme 9",
    "high-cavlc": "--profile high --8x8dct --no-cabac --partitions all --bframes 2 --ref 3",
    "high-matrix": "--profile high --8x8dct --cqm jvt --partitions all --bframes 2",
    "high-matrix-cavlc": "--profile high --8x8dct --cqm jvt --no-cabac --crf 12",
    "high-chroma": "--profile high --8x8dct --chroma-qp-offset 7 --crf 30 --slices 2 --constrained-intra",
    "high-lossy": "--profile high --8x8dct --crf 40 --bframes 3 --b-pyramid strict --deblock 6:6",
    "high-refresh": "--profile high --8x8dct --intra-refresh --bframes 1 --ref 5",
    "high-fine": "--profile high --8x8dct --qp 3 --bframes 1 --partitions all",
    "high-static": "--profile high --8x8dct --bframes 3 --direct auto --weightp 2 --qpmin 30",
}


def film(rng, width, height, count, still=False):
    """Raw frames with moving gradients, blocks and noise."""
    def noise(n):
        return bytes(rng.randrange(256) for _ in range(n))

    texture = [noise(64) for _ in range(64)]
    boxes = [[rng.randrange(width), rng.randrange(height), rng.randrange(-5, 6), rng.randrange(-4, 5), rng.randrange(8, 32)] for _ in range(4)]
    frames = []
    for n in range(count):
        light = rng.choice((0, 0, 10, 25)) if not still else 0
        y = bytearray((x * 2 + r * 3 + (0 if still else n * 4) + light) % 220 + 16 for r in range(height) for x in range(width))
        u = bytearray((x + 2 * r + n) % 200 + 20 for r in range(height // 2) for x in range(width // 2))
        v = bytearray((3 * x - r - 2 * n) % 200 + 20 for r in range(height // 2) for x in range(width // 2))
        for i, (bx, by, dx, dy, size) in enumerate(boxes):
            if still and i:
                continue
            for r in range(size):
                for c in range(size):
                    px, py = (bx + n * dx + c) % width, (by + n * dy + r) % height
                    y[py * width + px] = texture[(r + i * 9) % 64][c]
                    if c % 2 == 0 and r % 2 == 0:
                        u[py // 2 * (width // 2) + px // 2] = texture[r][(c + 32) % 64]
        frames.append(bytes(y + u + v))
    return b"".join(frames)


def encode(raw, width, height, options):
    """Access units of an encoded film."""
    with tempfile.TemporaryDirectory(prefix="media-film-", dir=ROOT / "target") as folder:
        source, target = Path(folder) / "film.yuv", Path(folder) / "film.264"
        source.write_bytes(raw)
        subprocess.run(["x264", *BASE, *options.split(), "--input-res", f"{width}x{height}", "-o", target, source], check=True,
                       capture_output=True)
        return units(target.read_bytes())


def units(data):
    """Split a stream before every first slice, with the parameter sets that lead it."""
    parts = data.split(b"\0\0\1")[1:]
    out, open_unit = [b""], False
    for part in parts:
        kind = part[0] & 31
        coded = kind in (1, 5)
        if open_unit and (not coded or part[1] & 0x80):
            out.append(b"")
            open_unit = False
        out[-1] += b"\0\0\1" + part.rstrip(b"\0")
        open_unit = open_unit or coded
    return out


def play(p, stream, width, height, individual=1, target="notice"):
    pitch, rows = width + 255 & ~255, height + 15 & ~15
    size = pitch * rows * 3 // 2
    p.call("H264DECInitParam", 0x40000 + size, WORK)
    p.call("H264DECSetParam_FPTR_OUTPUT", WORK, p.callback("notice", DUMP) if target else 0)
    p.call("H264DECSetParam_OUTPUT_PER_FRAME", WORK, individual)
    p.call("H264DECSetParam_USER_MEMORY", WORK, 0x1234567)
    p.call("H264DECOpen", WORK)
    p.call("H264DECBegin", WORK)
    at = INPUT
    for n, unit in enumerate(stream):
        p.put(at, unit)
        p.call("H264DECSetBitstream", WORK, at, len(unit), floats=(n / 30,))
        p.call("H264DECExecute", WORK, IMAGES + n * size)
        p.digest(WORK + 0x100, 0x200)
        at += len(unit) + 3 & ~3
    assert at <= IMAGES
    p.call("H264DECEnd", WORK)
    p.call("H264DECClose", WORK)
    p.digest(WORK, 0x300)
    p.digest(IMAGES, len(stream) * size)


def movie_cases(seed):
    rng = random.Random(seed)
    encoded = {}
    for name, options in VIDEO.items():
        width, height = rng.choice(((96, 80), (128, 64), (90, 74), (64, 96)))
        stream = encode(film(rng, width, height, 12, name.endswith("static")), width, height, options)
        encoded[name] = stream, width, height
        p = Program(0x400000)
        play(p, stream, width, height, rng.randrange(2))
        yield f"video-{name}", p
    # Damage inside the coded samples, which the checks cannot see in arithmetic slices.
    for n in range(60):
        name = rng.choice(list(encoded))
        stream, width, height = encoded[name]
        stream = [bytearray(u) for u in stream]
        for _ in range(rng.choice((1, 1, 3))):
            unit = rng.choice(stream)
            place = rng.randrange(len(unit) // 2, len(unit)) if rng.random() < 0.7 else rng.randrange(4, len(unit))
            if rng.random() < 0.2:
                del unit[place:]
            else:
                unit[place] ^= 1 << rng.randrange(8)
        p = Program(0x400000)
        play(p, [bytes(u) for u in stream], width, height)
        yield f"damage{n}-{name}", p
    # Pictures lost between others.
    for n in range(12):
        name = rng.choice(list(encoded))
        stream, width, height = encoded[name]
        stream = [u for i, u in enumerate(stream) if i == 0 or rng.random() < 0.8]
        p = Program(0x400000)
        play(p, stream, width, height, rng.randrange(2), rng.choice(("notice", "")))
        yield f"lost{n}-{name}", p


def nested(*calls):
    """A callback that makes calls of its own with constant arguments."""
    helper = Program()
    for name, *args in calls:
        helper.call(name, *args, keep=False)
    return 0x7C0802A6, 0x9421FFC0, 0x90010044, *helper.code, 0x80010044, 0x38210040, 0x7C0803A6, 0x4E800020


def movie_faults(seed):
    """Calls in any order with odd arguments, damaged headers, two decoders and calls from callbacks."""
    rng = random.Random(seed)
    films = [encode(film(rng, 32, 32, 9), 32, 32, VIDEO[name] + extra) for name, extra in (
        ("baseline", ""), ("main-spatial", ""), ("main-pyramid", ""), ("high-cavlc", ""), ("main-temporal-cavlc", ""), ("high-matrix", " --colorprim bt709 --videoformat pal --sar 4:3 --crop-rect 2,0,4,6"),
        ("baseline-slices", " --nal-hrd vbr --vbv-maxrate 500 --vbv-bufsize 500"), ("main-plain", " --tff"), ("high", " --profile high --keyint 3"))]
    size = 256 * 32 * 3 // 2
    second = WORK + 0x14000
    # The default heap begins after the data, and its header belongs to another provider.
    odd = (0, 1, 2, 16, 0x100, 0x1000, 0xFFFFFFFF, DATA + 0x3FFFF0, 0x0F000000, 0x20000000, 0x01000000, WORK, WORK + 0x100)

    def damage(unit, reach):
        unit = bytearray(unit)
        for _ in range(rng.choice((1, 1, 2))):
            unit[rng.randrange(3, min(len(unit), reach))] ^= 1 << rng.randrange(8)
        return bytes(unit)

    for n in range(400):
        p = Program(0x400000)
        works = [WORK, second]
        pool, at = [], INPUT
        streams_ = [list(rng.choice(films)) for _ in works]
        calm = n % 3 != 0
        for i, stream in enumerate(streams_):
            for k, unit in enumerate(stream):
                if rng.random() < (0.02 if calm else 0.15):
                    unit = damage(unit, rng.choice((12, 30, 60)))
                if rng.random() < 0.05:
                    unit = unit + rng.choice((b"\0", b"\0\0\0", b"\0\0\1\x09\x10", b"\0\0\1\x06\x05\x01\x01\x80", b"\0\0\1", b"\0\0\1\x0a", b"\0\0\1\x0c\xff\x80", b"\0\0\1\x4f\x80", b"\x80"))
                if rng.random() < 0.03:
                    unit = unit[:rng.randrange(1, len(unit) + 1)]
                stream[k] = unit
                p.put(at, unit)
                pool.append((i, k, at, len(unit)))
                at += len(unit) + 3 & ~3
        images = [IMAGES + size * k for k in range(24)]
        inner = [(rng.choice(("H264DECClose", "H264DECEnd", "H264DECBegin", "H264DECOpen")), rng.choice(works)),
                 ("H264DECSetBitstream", rng.choice(works), *rng.choice(pool)[2:]),
                 ("H264DECExecute", rng.choice(works), rng.choice(images)),
                 ("OSExitThread", 5), ("DCInvalidateRange", rng.choice(images), 256), ("H264DECSetParam_USER_MEMORY", rng.choice(works), 7)]
        p.callback("plain", DUMP)
        p.callback("busy", *nested(*rng.sample(inner, rng.choice((1, 1, 2)))))
        target = "plain" if rng.random() < 0.7 else "busy"
        p.call("H264DECMemoryRequirement", rng.choice((66, 77, 100, 100, 88)), rng.choice((30, 41, 51, 9)), 32, 32, BLOCK)
        for i, w in enumerate(works):
            _, _, first, length = next(x for x in pool if x[0] == i)
            p.call("H264DECGetImageSize", first, length, rng.choice((0, 0, 3, 4, 40)), BLOCK + 8, BLOCK + 12)
            p.call("H264DECCheckMemSegmentation", w, rng.choice((0x14000, 0x11800, 0)))
            p.call("H264DECInitParam", 0x14000 if calm or rng.random() < 0.9 else rng.choice((0x11800, 0x100, 0)), w)
            p.call("H264DECSetParam_FPTR_OUTPUT", w, target if rng.random() < 0.95 else rng.choice((0, WORK)))
            p.call("H264DECSetParam_OUTPUT_PER_FRAME", w, rng.randrange(2))
            p.call("H264DECSetParam_USER_MEMORY", w, rng.choice((0, 5, BLOCK, INPUT)))
            p.call("H264DECOpen", w)
            p.call("H264DECBegin", w)
        queue = [[x for x in pool if x[0] == i] for i in (0, 1)]
        shown = 0
        for _ in range(rng.randrange(2, 20)):
            i = 0 if rng.random() < 0.7 else 1
            if rng.random() < (0.05 if calm else 0.3):
                name = rng.choice(("Open", "Begin", "SetBitstream", "Execute", "End", "Close", "SetParam_OUTPUT_PER_FRAME", "InitParam",
                                   "SetParam_FPTR_OUTPUT", "SetParam_USER_MEMORY", "CheckMemSegmentation", "GetImageSize", "MemoryRequirement"))
                values = [rng.choice(works), rng.choice(odd + tuple(images)), rng.choice(odd), rng.choice((BLOCK, WORK, 0)), BLOCK + 4]
                if name == "InitParam":
                    values = [0x14000, rng.choice((WORK, IMAGES + 0x100000, WORK + 0x8000))]
                p.call("H264DEC" + name, *values, floats=(rng.choice((0.5, 1.5, float("inf"), float("nan"))),))
                continue
            if not queue[i]:
                continue
            _, _, place, length = queue[i].pop(0)
            if rng.random() < 0.05:
                p.put(BLOCK, bytes(64))
                p.call("AXInit", keep=False)
            p.call("H264DECSetBitstream", works[i], place, length, floats=(shown / 7,))
            p.call("H264DECExecute", works[i], images[shown % 24])
            shown += 1
            p.digest(works[i] + 0x100, 0x200)
        order = [("End", 0), ("Close", 0), ("End", 1), ("Close", 1)]
        if not calm:
            rng.shuffle(order)
        for name, i in order:
            p.call("H264DEC" + name, works[i])
            p.digest(works[i] + 0x100, 0x200)
        p.digest(IMAGES, size * 24)
        yield f"order {n}", p


def compare(cases, original, exe, keep):
    failures = []

    def one(case):
        name, program = case
        path = keep / (name.replace(" ", "-").replace("/", "-") + ".rpx")
        path.write_bytes(program.build())
        report = path.with_suffix(".json")
        args = ["run", path, "--max-cycles", "4000000000"]
        for _ in range(8):
            theirs = subprocess.run([original, *args, "--report", report], capture_output=True, text=True, timeout=50)
            # Its check of the file's timestamps can trip over a file this new.
            text = report.read_text() if report.exists() else ""
            if "source changed" not in theirs.stderr + text and (not text or json.loads(text)["wii_u"]["execution"]):
                break
            time.sleep(0.1)
        if not report.exists():
            return f"{name}: the reference gave no report: {theirs.stderr[-300:]}"
        expected = json.loads(report.read_text())["wii_u"]["execution"]
        if not expected:
            return f"{name}: the reference did not run it: {theirs.stderr[-300:]}"
        ours = subprocess.run([exe, *args], capture_output=True, text=True, timeout=50)
        if not ours.stdout:
            return f"{name}: no report: {ours.stderr[-300:]}"
        path.with_suffix(".ours.json").write_text(ours.stdout)
        actual = json.loads(ours.stdout)
        if not actual:
            return f"{name}: an empty report: {ours.stdout[:300]}"
        # Other media providers report beside these.
        if expected.get("media") and actual.get("media"):
            expected["media"] = {k: v for k, v in expected["media"].items() if k in actual["media"]}
        try:
            differ(name, actual, expected)
        except AssertionError as e:
            return str(e)[:900]
        stops[expected["stop"], (expected.get("fault") or {}).get("kind")] = stops.get(
            (expected["stop"], (expected.get("fault") or {}).get("kind")), 0) + 1
        path.unlink()
        return None

    stops = {}
    with ThreadPoolExecutor(min(6, os.cpu_count())) as pool:
        results = list(pool.map(one, cases))
    failures = [r for r in results if r]
    return len(results), stops, failures


GROUPS = {"audio": audio_cases, "faults": audio_faults, "compression": compression_cases, "heap": heap_cases, "movie": movie_cases,
          "movie-faults": movie_faults}

if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("groups", nargs="*", default=["audio", "faults", "compression", "movie", "movie-faults"])
    parser.add_argument("--original", type=Path, default=ROOT / "target/cafe-reference/original")
    parser.add_argument("--exe", type=Path, default=ROOT / "target/wii-u")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--only", default="")
    args = parser.parse_args()
    (ROOT / "target").mkdir(exist_ok=True)
    keep = Path(tempfile.mkdtemp(prefix="media-", dir=ROOT / "target"))
    bad = False
    for group in args.groups:
        cases = [c for c in GROUPS[group](args.seed) if args.only in c[0]]
        count, stops, failures = compare(cases, args.original.resolve(), args.exe.resolve(), keep)
        print(f"{group}: {count - len(failures)} of {count} match", {" ".join(filter(None, k)): v for k, v in stops.items()})
        for f in failures[:12]:
            print("  ", f)
        bad = bad or bool(failures)
    if not bad:
        shutil.rmtree(keep)
    raise SystemExit(bad)
