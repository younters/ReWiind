// Builds a game with the browser's compiler in Node: node compile-check.mjs WEB_HOST DISC OUT_DIRECTORY [PARTS]
import { closeSync, mkdirSync, openSync, readFileSync, readSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { compilePart, finishGame } from "./compile-game.mjs";

const [host, path, out, parts = "1"] = process.argv.slice(2);
if (!out) throw new Error("Usage: node compile-check.mjs WEB_HOST DISC OUT_DIRECTORY [PARTS]");
const file = openSync(path, "r");
const disc = {
    size: statSync(path).size,
    read(offset, output) {
        for (let at = 0; at < output.length;) {
            const count = readSync(file, output, at, output.length - at, offset + at);
            if (!count) return false;
            at += count;
        }
        return true;
    },
};
const compiler = await WebAssembly.compile(readFileSync(join(host, "demo/compiler.wasm")));
const base = new Uint8Array(readFileSync(join(host, "demo/base.wasm")));
const room = JSON.parse(readFileSync(join(host, "demo/base.json"), "utf8"));
const channel = path.toLowerCase().endsWith(".wad");
const seconds = since => ((performance.now() - since) / 1000).toFixed(2) + " s";
mkdirSync(out, { recursive: true });

const began = performance.now();
let game, order, step;
const objects = [];
for (let part = 0; part < Number(parts); part++) {
    const made = await compilePart(compiler, disc, {
        channel, part, parts: Number(parts),
        progress(now) {
            if (now.step !== step) console.error(`${seconds(began)}  ${step = now.step}`);
        },
    });
    game ??= made.game;
    order ??= made.order;
    objects.push(...made.objects);
}
closeSync(file);
objects.forEach((object, index) => writeFileSync(join(out, `object${index}.o`), object));
const linking = performance.now();
const { start, code } = await finishGame(compiler, base, room, objects, order);
writeFileSync(join(out, "rewiind-game-play-start.wasm"), start);
if (code) writeFileSync(join(out, "rewiind-game-play-code.wasm"), Buffer.concat(code));
writeFileSync(join(out, "game.json"), JSON.stringify(game, null, 1) + "\n");
console.error(`${seconds(began)}  linked in ${seconds(linking)}: ${start.length} and ${code ? code[0].length + code[1].length : 0} bytes`);
for (const module of code ? [start, Buffer.concat(code)] : [start]) if (!WebAssembly.validate(module)) await WebAssembly.compile(module);
console.log(JSON.stringify(game));
console.error(`peak ${(process.resourceUsage().maxRSS / 1024).toFixed(0)} MiB`);
