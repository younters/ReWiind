import { closeSync, existsSync, openSync, readFileSync, readSync, statSync, writeFileSync } from "node:fs";
import { resolve, sep } from "node:path";
import { markOf } from "./code-loader.mjs";
import { instantiate } from "./machine.mjs";
import { joined, readIndex, readPack } from "./packs.mjs";

const [disc, prefix, ...args] = process.argv.slice(2);
if (!disc || !prefix || args.length % 2) {
    throw new Error("Usage: node node-check.mjs DISC OUTPUT_PREFIX [--input FILE] [--config FILE] [--cycles N] [--frames N] [--code-at FIELD|wanted]");
}
const root = resolve(disc);
const directory = statSync(root).isDirectory();
const channel = !directory && root.toLowerCase().endsWith(".wad");
const options = { directory, channel, frame_hashes: true, capture: true };
// Runs the Play build of a site's title: with its first file, and from this field on with the rest of its code
// (docs/web.md). With "wanted", each piece of a large game comes when the game gets to it.
let codeAt;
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
    if (name === "--code-at" && value === "wanted") {
        codeAt = value;
        continue;
    }
    const number = Number(value);
    if (!Number.isSafeInteger(number) || number < 0) throw new Error("Expected a non-negative integer");
    if (name === "--cycles" || name === "--max-cycles") options.max_cycles = number;
    else if (name === "--frames") options.frames = number;
    else if (name === "--code-at") codeAt = number;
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
const read = name => WebAssembly.compile(readFileSync(new URL(name, import.meta.url)));
const module = await read(codeAt === undefined ? "rewiind-game.wasm" : "rewiind-game-play-start.wasm");
// A small game has all its code in the first file.
const more = "rewiind-game-play-code.wasm";
const code = codeAt !== undefined && existsSync(new URL(more, import.meta.url)) ? await read(more) : undefined;
const pieces = [], homes = new Map(), folder = new URL("packs/", import.meta.url);
let index;
if (codeAt !== undefined && existsSync(folder)) {
    index = await readIndex(readFileSync(new URL("index.bin", folder)), markOf(module));
    const packs = await Promise.all(index.sizes.map((_, pack) => pack && readPack(readFileSync(new URL(`${pack}.bin`, folder)), pack, index)));
    for (const [number, own] of index.places.entries()) {
        const regions = index.regions[number];
        if (own) pieces.push({ regions, piece: packs[own.pack].subarray(own.from, own.end) });
        for (let i = 0; i < regions.length; i += 2) for (let j = 0; j < regions[i + 1]; j++) homes.set(regions[i] + j, pieces.at(-1));
    }
}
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
    for (let whole = !code, waiting = new Set(pieces); ;) {
        if (waiting.size) {
            const own = [...codeAt === "wanted" ? new Set(machine.wanted().map(region => homes.get(region)).filter(piece => waiting.has(piece)))
                : machine.metric(3) >= codeAt ? waiting : []];
            for (const piece of own) waiting.delete(piece);
            // Modules of about the size that the page makes.
            for (const some = own.splice(0); some.length;) {
                const now = some.splice(0, 400);
                machine.bring([{ module: await WebAssembly.compile(joined(index, now.map(({ piece }) => piece))), regions: now.flatMap(({ regions }) => regions) }]);
            }
        }
        if (!whole && machine.metric(3) >= codeAt) {
            await machine.complete(code);
            whole = true;
        }
        if (!machine.step()) break;
    }
} finally {
    const runMs = performance.now() - started;
    machine.finish();
    console.log(JSON.stringify({ compileMs, runMs, cycles: machine.metric(0), fields: machine.metric(3), startMemoryBytes, memoryBytes: machine.memoryBytes() }));
}
