#!/usr/bin/env python3
"""Compile the Wii U renderer's shader text to SPIR-V and ask others what they think of it.

The texts are the kernels of `gx2` and the saved ones of `blood/pkg/msl_texts`, and files given as arguments. `spirv-val`
checks each module, and a Vulkan driver makes a pipeline of each and runs the kernel `answers`, which writes what it computes
beside what that has to be. What is not installed is left out and named. Each text is compiled for bound buffers and for
addresses of buffers.

    scripts/cafe/msl.py [--exe target/msl-texts] [FILE...]
"""
import argparse, ctypes, ctypes.util, pathlib, shutil, statistics, struct, subprocess, sys, tempfile, time

ROOT = pathlib.Path(__file__).resolve().parents[2]
FACTS = 112  # the word of buffer 0 after which addresses stand


class Driver:
    """As much Vulkan as it takes to make pipelines and run one kernel, without its headers."""

    def __init__(self, cpu):
        name = ctypes.util.find_library("vulkan")
        if not name: raise LookupError("no Vulkan loader")
        self.vk, self.kept = ctypes.CDLL(name), []
        app = self.record("IPPIPII", 0, 0, 0, 0, 0, 0, 1 << 22 | 3 << 12)
        made = ctypes.c_void_p()
        if self.call("vkCreateInstance", self.record("IPIPIPIP", 1, 0, 0, app, 0, 0, 0, 0), None, ctypes.byref(made)): raise LookupError("no Vulkan driver")
        count = ctypes.c_uint32(8)
        devices = (ctypes.c_void_p * 8)()
        self.call("vkEnumeratePhysicalDevices", made, ctypes.byref(count), devices)
        found = []
        for physical in devices[:count.value]:
            text = ctypes.create_string_buffer(2048)
            self.call("vkGetPhysicalDeviceProperties", physical, text)
            version, kind = struct.unpack_from("I", text)[0], struct.unpack_from("I", text, 16)[0]
            if version >= 1 << 22 | 3 << 12 and (kind == 4) == cpu: found.append((physical, text[20:276].split(b"\0")[0].decode()))
        if not found: raise LookupError("no device with Vulkan 1.3")
        self.physical, self.name = ctypes.c_void_p(found[0][0]), found[0][1]
        self.extensions = self.list_extensions()
        self.device = self.open()

    def record(self, fields, *values):
        """The address of a struct with C's alignment, which lives as long as the driver."""
        return self.address(struct.pack("@" + fields + "0P", *values))

    def address(self, data):
        self.kept.append(ctypes.create_string_buffer(data, max(len(data), 1)))
        return ctypes.addressof(self.kept[-1])

    def call(self, name, *values):
        """Call a function. Numbers go as 64 bits, in which C finds the smaller ones as well."""
        return getattr(self.vk, name)(*[ctypes.c_uint64(v) if isinstance(v, int) else v for v in values])

    def list_extensions(self):
        count = ctypes.c_uint32()
        self.call("vkEnumerateDeviceExtensionProperties", self.physical, None, ctypes.byref(count), None)
        data = ctypes.create_string_buffer(260 * count.value)
        self.call("vkEnumerateDeviceExtensionProperties", self.physical, None, ctypes.byref(count), data)
        return {data[260 * i:260 * i + 256].split(b"\0")[0].decode() for i in range(count.value)}

    def open(self):
        # Ask for the features and enable all there are: of 1.3, 1.2, 1.1 and 1.0, then of the fused sum.
        names = [n for n in ("VK_EXT_shader_stencil_export", "VK_KHR_shader_fma") if n in self.extensions]
        self.fused = "VK_KHR_shader_fma" in names
        chain = self.record("IP3I", 1000579000, 0, 0, 0, 0) if self.fused else 0
        for kind, flags in ((53, 15), (51, 47), (49, 12)): chain = self.record(f"IP{flags}I", kind, chain, *[0] * flags)
        features = self.record("IP55I", 1000059000, chain, *[0] * 55)
        self.call("vkGetPhysicalDeviceFeatures2", self.physical, features)
        listed = self.address(struct.pack(f"{len(names)}P", *[self.address(n.encode() + b"\0") for n in names]))
        queue = self.record("IPIIIP", 2, 0, 0, 0, 1, self.address(struct.pack("f", 1)))
        made = ctypes.c_void_p()
        self.check(self.call("vkCreateDevice", self.physical, self.record("IPIIPIPIPP", 3, features, 0, 1, queue, 0, 0, len(names), listed, 0), None, ctypes.byref(made)), "a device")
        return made

    def check(self, result, what):
        if result: raise RuntimeError(f"{what}: Vulkan error {result}")

    def create(self, what, info):
        made = ctypes.c_uint64()
        self.check(self.call("vkCreate" + what, self.device, info, None, ctypes.byref(made)), what)
        return made.value

    def layout(self, bindings):
        sets = []
        for number in (0, 1):
            listed = []
            for use, slot in bindings:
                kind = {"Uniform": 6, "Storage": 7, "Texture": 2, "Sampler": 0}.get(use)
                if kind is not None and (kind < 6) == number: listed.append(struct.pack("@IIIIP", slot + 32 * (use == "Sampler"), kind, 1, 0x7fffffff, 0))
            sets.append(self.create("DescriptorSetLayout", self.record("IPIIP", 32, 0, 0, len(listed), self.address(b"".join(listed)))))
        return self.create("PipelineLayout", self.record("IPIIPIP", 30, 0, 0, 2, self.address(struct.pack("2Q", *sets)), 1, self.address(struct.pack("3I", 0x7fffffff, 0, 8)))), sets

    def pipeline(self, stage, words, layout, vertex=0):
        """A pipeline of one module, or of a fragment module after a given vertex module. Answers both and the time."""
        module = self.create("ShaderModule", self.record("IPIQP", 16, 0, 0, len(words), self.address(words)))
        main = self.address(b"main\0")
        part = lambda bit, module: struct.pack("@IPIIQPP", 18, 0, 0, bit, module, main, 0)
        made = ctypes.c_uint64()
        if stage == "Kernel":
            info = self.address(struct.pack("@IPI0P", 29, 0, 0) + part(32, module) + struct.pack("@QQi0P", layout, 0, -1))
            call = "vkCreateComputePipelines"
        else:
            parts = part(1, module) if stage == "Vertex" else part(1, vertex) + part(16, module)
            rendering = self.address(struct.pack("@IPIIPII", 1000044002, 0, 0, 8, self.address(struct.pack("8I", *[37] * 8)), 130, 130))
            state = [
                self.record("IPIIPIP", 19, 0, 0, 0, 0, 0, 0), self.record("IPIII", 20, 0, 0, 3, 0), 0, self.record("IPIIPIP", 22, 0, 0, 1, 0, 1, 0)
                , self.record("IP7I4f", 23, 0, *[0] * 7, 0, 0, 0, 1), self.record("IPIIIfPII", 24, 0, 0, 1, 0, 0, 0, 0, 0)
                , self.record("IPIIIIII7I7Iff", 25, 0, *[0] * 22), self.record("IPIIIIP4f", 26, 0, 0, 0, 0, 8, self.address(struct.pack("8I", *[0] * 7, 15) * 8), 0, 0, 0, 0)
                , self.record("IPIIP", 27, 0, 0, 3, self.address(struct.pack("3I", 0, 1, 2)))
            ]
            info = self.record("IPIIP9PQQIQi", 28, rendering, 0, len(parts) // 48, self.address(parts), *state, layout, 0, 0, 0, -1)
            call = "vkCreateGraphicsPipelines"
        start = time.perf_counter()
        self.check(self.call(call, self.device, 0, 1, info, None, ctypes.byref(made)), "a pipeline")
        return made.value, module, time.perf_counter() - start

    def buffer(self, size):
        """A mapped buffer with an address."""
        made = self.create("Buffer", self.record("IPIQIIIP", 12, 0, 0, size, 0x20030, 0, 0, 0))
        need = ctypes.create_string_buffer(24)
        self.call("vkGetBufferMemoryRequirements", self.device, made, need)
        size, _, types = struct.unpack("@QQI", need[:20])
        heaps = ctypes.create_string_buffer(1024)
        self.call("vkGetPhysicalDeviceMemoryProperties", self.physical, heaps)
        kinds = struct.unpack_from("65I", heaps)
        kind = next(i for i in range(kinds[0]) if types >> i & 1 and kinds[1 + 2 * i] & 6 == 6)
        memory, place = ctypes.c_uint64(), ctypes.c_void_p()
        flags = self.record("IPII", 1000060000, 0, 2, 0)
        self.check(self.call("vkAllocateMemory", self.device, self.record("IPQI", 5, flags, size, kind), None, ctypes.byref(memory)), "memory")
        self.check(self.call("vkBindBufferMemory", self.device, made, memory, 0), "memory of a buffer")
        self.check(self.call("vkMapMemory", self.device, memory, 0, size, 0, ctypes.byref(place)), "mapped memory")
        self.vk.vkGetBufferDeviceAddress.restype = ctypes.c_uint64
        address = self.call("vkGetBufferDeviceAddress", self.device, self.record("IPQ", 1000244001, 0, made))
        return made, place.value, address

    def run(self, words, bindings):
        """Run a kernel once with word `i` of buffer 0 being `i`, and answer the words of buffer 1."""
        size = 65536
        buffers = [self.buffer(size) for _ in range(3)]
        facts = list(range(FACTS)) + [part for _, _, address in buffers for part in (address & 0xffffffff, address >> 32)]
        ctypes.memmove(buffers[0][1], struct.pack(f"{len(facts)}I", *facts), 4 * len(facts))
        for _, place, _ in buffers[1:]: ctypes.memset(place, 0, size)
        layout, sets = self.layout(bindings)
        pipeline, _, _ = self.pipeline("Kernel", words, layout)
        pool = self.create("DescriptorPool", self.record("IPIIIP", 33, 0, 0, 1, 2, self.address(struct.pack("4I", 6, 4, 7, 4))))
        chosen = ctypes.c_uint64()
        self.check(self.call("vkAllocateDescriptorSets", self.device, self.record("IPQIP", 34, 0, pool, 1, self.address(struct.pack("Q", sets[0]))), ctypes.byref(chosen)), "a descriptor set")
        for use, slot in bindings:
            if use == "Address": continue
            info = self.address(struct.pack("3Q", buffers[slot][0], 0, size))
            self.call("vkUpdateDescriptorSets", self.device, 1, self.record("IPQIIIIPPP", 35, 0, chosen.value, slot, 0, 1, 6 if use == "Uniform" else 7, 0, info, 0), 0, None)
        commands, queue = ctypes.c_void_p(), ctypes.c_void_p()
        pool = self.create("CommandPool", self.record("IPII", 39, 0, 0, 0))
        self.check(self.call("vkAllocateCommandBuffers", self.device, self.record("IPQII", 40, 0, pool, 0, 1), ctypes.byref(commands)), "commands")
        self.check(self.call("vkBeginCommandBuffer", commands, self.record("IPIP", 42, 0, 1, 0)), "commands")
        self.call("vkCmdBindPipeline", commands, 1, pipeline)
        self.call("vkCmdBindDescriptorSets", commands, 1, layout, 0, 1, ctypes.byref(chosen), 0, None)
        # A kernel asks how many threads there are and which one is the first.
        self.call("vkCmdPushConstants", commands, layout, 0x7fffffff, 0, 8, self.address(struct.pack("2I", 1, 0)))
        self.call("vkCmdDispatch", commands, 1, 1, 1)
        self.call("vkCmdPipelineBarrier", commands, 0x800, 0x4000, 0, 1, self.record("IPII", 46, 0, 0x40, 0x2000), 0, None, 0, None)
        self.check(self.call("vkEndCommandBuffer", commands), "commands")
        self.call("vkGetDeviceQueue", self.device, 0, 0, ctypes.byref(queue))
        self.check(self.call("vkQueueSubmit", queue, 1, self.record("IPIPPIPIP", 4, 0, 0, 0, 0, 1, self.address(struct.pack("P", commands.value)), 0, 0), 0), "the queue")
        self.check(self.call("vkQueueWaitIdle", queue), "the queue")
        return struct.unpack(f"{size // 4}I", ctypes.string_at(buffers[1][1], size))


def spread(values, unit): return f"{statistics.median(values):.2f} {unit} in the middle, {max(values):.2f} at most"


def compile_all(exe, folder, options, texts):
    done = subprocess.run([exe, folder, *options, *texts], capture_output=True, text=True)
    if done.returncode: sys.exit(f"The texts do not compile:\n{done.stderr}")
    programs = []
    for line in done.stdout.splitlines():
        file, stage, *facts = line.split()
        uses = [(use.removeprefix("Use."), int("".join(c for c in rest if c.isdigit()))) for use, rest in (f.split(":") for f in facts[3:])]
        programs.append((folder / file, stage.removeprefix("Stage."), uses, int(facts[2][3:]) / 1000))
    return programs


def validate(programs):
    for file, *_ in programs:
        done = subprocess.run(["spirv-val", "--target-env", "vulkan1.3", file], capture_output=True, text=True)
        if done.returncode: sys.exit(f"{file.name} is not valid: {done.stderr}")


def drive(driver, programs, way):
    # Any fragment program can follow the one that fills the screen: what it does not get is undefined, and nothing is drawn.
    before = driver.create("ShaderModule", driver.record("IPIQP", 16, 0, 0, len(driver.screen), driver.address(driver.screen)))
    times = []
    for file, stage, uses, _ in programs:
        words = file.read_bytes()
        layout, _ = driver.layout(uses)
        try: times.append(1000 * driver.pipeline(stage, words, layout, before)[2])
        except RuntimeError as problem: sys.exit(f"{file.name}: {problem}")
        if file.name.startswith("answers-"):
            out = driver.run(words, uses)
            last = max(i for i, word in enumerate(out) if word) // 2 + 1
            wrong = [f"{i}: {out[2 * i]:#x} instead of {out[2 * i + 1]:#x}" for i in range(last) if out[2 * i] != out[2 * i + 1]]
            if wrong or last < 50: sys.exit(f"Wrong answers for {way}, {last} given:\n" + "\n".join(wrong))
            print(f"  {last} answers are right")
    print(f"  {driver.name} made {len(times)} pipelines, {spread(times, 'ms')}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--exe", type=pathlib.Path, default=ROOT / "target/msl-texts", help="the program of blood/pkg/msl_texts")
    parser.add_argument("--cpu", action="store_true", help="use a driver that draws with the processor")
    parser.add_argument("files", nargs="*", type=pathlib.Path)
    args = parser.parse_args()
    driver = None
    try: driver = Driver(args.cpu)
    except LookupError as missing: print(f"Left out: pipelines, {missing}")
    tool = shutil.which("spirv-val")
    if not tool: print("Left out: spirv-val, which is not installed")
    with tempfile.TemporaryDirectory() as folder:
        fused = ["fused"] if driver and driver.fused else []
        ways = [("bound buffers", [], ["kernels", "written", *args.files]), ("addresses", [f"addresses={FACTS}", *fused], ["written", *args.files])]
        for number, (way, options, texts) in enumerate(ways):
            place = pathlib.Path(folder, str(number))
            place.mkdir()
            programs = compile_all(args.exe, place, options, texts)
            print(f"{len(programs)} programs for {way}{' and fused sums' * ('fused' in options)}, {spread([p[3] for p in programs], 'ms')}")
            if tool: validate(programs)
            if driver:
                if number == 0: driver.screen = (place / "scan-vertex_main.spv").read_bytes()
                drive(driver, programs, way)
    print("The shader compiler's programs are good")


if __name__ == "__main__": main()
