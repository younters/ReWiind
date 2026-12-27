import { closeSync, openSync, readFileSync, readSync, statSync, writeFileSync } from "node:fs";
import { resolve, sep } from "node:path";
import { instantiate } from "./machine.mjs";

const [disc, prefix, ...args] = process.argv.slice(2);
if (!disc || !prefix || args.length % 2) {
    throw new Error("Usage: node node-check.mjs DISC OUTPUT_PREFIX [--input FILE] [--config FILE] [--cycles N] [--frames N]");
}
const root = resolve(disc);
const directory = statSync(root).isDirectory();
const channel = !directory && root.toLowerCase().endsWith(".wad");
const options = { directory, channel, frame_hashes: true, capture: true };
for (let i = 0; i < args.length; i += 2) {
    const [name, value] = args.slice(i, i + 2);
    if (name === "--input") {
        options.script = readFileSync(value, "utf8");
        continue;
    }
    if (name === "--config") {
        options.settings = JSON.parse(readFileSync(value, "utf8"));
        continue;
    }
    const number = Number(value);
    if (!Number.isSafeInteger(number) || number < 0) throw new Error("Expected a non-negative integer");
    if (name === "--cycles" || name === "--max-cycles") options.max_cycles = number;
    else if (name === "--frames") options.frames = number;
    else throw new Error(`Unknown option ${name}`);
}
if (options.max_cycles === undefined && options.frames === undefined) options.frames = 60;

const files = [];
const source = {
    open(name) {
        const path = directory ? resolve(root, name) : root;
        if (directory && !path.startsWith(root + sep)) return -1;
        if (!directory && name) return -1;
        try {
            const stat = statSync(path);
            if (!stat.isFile()) return -1;
            return files.push({ path, size: stat.size }) - 1;
        } catch {
            return -1;
        }
    },
    size(id) {
        return files[id].size;
    },
    read(id, offset, output) {
        const fd = openSync(files[id].path, "r");
        try {
            for (let byte = 0; byte < output.length;) {
                const count = readSync(fd, output, byte, output.length - byte, offset + byte);
                if (!count) return false;
                byte += count;
            }
            return true;
        } finally {
            closeSync(fd);
        }
    },
};

const compileStart = performance.now();
const module = await WebAssembly.compile(readFileSync(new URL("alchemii-game.wasm", import.meta.url)));
const compileMs = performance.now() - compileStart;
const machine = await instantiate(module, source, options, {
    send(kind, bytes) {
        const suffix = { 2: "frames", 3: "audio", 4: "report" }[kind];
        if (suffix) writeFileSync(`${prefix}-${suffix}.json`, bytes);
    },
});
const startMemoryBytes = machine.memoryBytes();
const started = performance.now();
try {
    while (machine.step()) {}
} finally {
    const runMs = performance.now() - started;
    machine.finish();
    console.log(JSON.stringify({ compileMs, runMs, cycles: machine.metric(0), fields: machine.metric(3), startMemoryBytes, memoryBytes: machine.memoryBytes() }));
}
