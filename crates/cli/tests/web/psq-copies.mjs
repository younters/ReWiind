// Run the real browser machine and GPU copy protocol. This synthetic program
// stops before scanout. Only a pending XFB read needs a reply from the sink.
import { readFileSync } from "node:fs";
import { resolve, sep } from "node:path";
import { pathToFileURL } from "node:url";

const [site, directory, mode] = process.argv.slice(2);
const { instantiate } = await import(pathToFileURL(resolve(site, "machine.mjs")));
const module = await WebAssembly.compile(readFileSync(resolve(site, "alchemii-game.wasm")));
const files = [];
const source = {
    open(name) {
        const path = resolve(directory, name);
        if (!path.startsWith(resolve(directory) + sep)) return -1;
        try { return files.push(readFileSync(path)) - 1; } catch { return -1; }
    },
    size: id => files[id].length,
    read(id, offset, data) {
        if (offset + data.length > files[id].length) return false;
        data.set(files[id].subarray(offset, offset + data.length));
        return true;
    },
};
const options = { directory: true, gpu: true, capture: true, max_cycles: 100000, settings: { play: mode === "play" } };
const reads = [];
let report, width;
const machine = await instantiate(module, source, options, {
    graphics: {
        submit(kind, data) {
            if (kind !== 3) return 0;
            const copy = JSON.parse(new TextDecoder().decode(data));
            reads.push(copy.address);
            width = copy.bytes / 2; // one row of YUYV
            return 8 + width * 4;
        },
        receive(data) {
            const header = new DataView(data.buffer, data.byteOffset, 8);
            header.setUint32(0, width, true);
            header.setUint32(4, 1, true);
            data.fill(0xff, 8);
        },
    },
    send(kind, bytes) {
        if (kind === 4) report = JSON.parse(new TextDecoder().decode(bytes));
    },
});
while (machine.step()) {}
machine.finish();
console.log(JSON.stringify({ reads, report }));
