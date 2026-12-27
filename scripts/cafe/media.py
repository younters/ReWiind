"""Compare the audio, compression and video services with the reference build on synthetic programs."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import random
import struct
import subprocess
import tempfile
import time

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


ZLIB = {"adler32", "crc32", "compress", "compressBound", "deflate", "deflateEnd", "deflateInit2_", "deflateInit_", "deflateReset",
        "inflate", "inflateEnd", "inflateInit2_", "inflateInit_", "inflateReset", "inflateReset2", "uncompress"}


def halves(*values):
    return struct.pack(f">{len(values)}H", *(v & 0xFFFF for v in values))


SOURCE, OFFSETS, SENDS, BLOCK, AREA = DATA + 0x6000, DATA + 0x7000, DATA + 0x7800, DATA + 0x7900, DATA + 0x10000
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
        p.call("AXInit")
        p.call("MIXInit")
        v = voice(p, rng, rng.choice((0, 10, 25)))
        p.call("AXSetVoiceDeviceMix", v, 0, 0, SENDS)
        p.call("AXSetVoiceState", v, 1)
        places = (SOURCE, SOURCE + 1, SOURCE + 8, BLOCK, BLOCK + 2, AREA, AREA + 4, OFFSETS, 0x01560000, DATA + 0x3E000, ENTRY)
        for _ in range(rng.randrange(2, 12)):
            name = rng.choice(names if rng.random() < 0.6 else others)
            args = [rng.choice(simple if rng.random() < 0.65 else places) for _ in range(9)]
            if name in names and rng.random() < 0.97:
                args[0] = v
                if rng.random() < 0.9:
                    args[1] = rng.choice(places[:8:2]) if name.endswith(pointers) else rng.choice((0, 1, 1, 2, 40))
                    args[2:4] = rng.choice((0, 1)), rng.choice((BLOCK, SENDS))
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
            if "source changed" not in theirs.stderr and not (report.exists() and "source changed" in report.read_text()):
                break
            time.sleep(0.1)
        if not report.exists():
            return f"{name}: the reference gave no report: {theirs.stderr[-300:]}"
        expected = json.loads(report.read_text())["wii_u"]["execution"]
        ours = subprocess.run([exe, *args], capture_output=True, text=True, timeout=50)
        if not ours.stdout:
            return f"{name}: no report: {ours.stderr[-300:]}"
        path.with_suffix(".ours.json").write_text(ours.stdout)
        actual = json.loads(ours.stdout)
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


GROUPS = {"audio": audio_cases, "faults": audio_faults, "heap": heap_cases}

if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("groups", nargs="*", default=["audio", "faults"])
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
    raise SystemExit(bad)
