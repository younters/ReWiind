// Runs the game compiler (blood/pkg/web_compiler) on a disc image. The compile worker and the Node check share this.
import { joinPieces, linkGame } from "./link-game.mjs";

const decoder = new TextDecoder();
const DISC = 0, MODULE = 1, ORDER = 2;
const STEP = 2, COUNT = 3, OBJECT = 4, GAME = 5, REGIONS = 6, START = 7, CODE = 8;

/** A fresh compiler. Its memory never shrinks, so each job has its own. */
async function start(compiler, { files, received }) {
    let memory, error;
    const bytes = (address, length) => new Uint8Array(memory.buffer, address >>> 0, length >>> 0);
    const { exports } = await WebAssembly.instantiate(compiler, {
        rewiind: {
            file_size: id => BigInt(files[id]?.size ?? -1),
            read_file: (id, offset, address, length) => {
                try {
                    return files[id]?.read(Number(offset), bytes(address, length)) ? 0 : 1;
                } catch (reason) {
                    error = `The disc image could not be read (${reason?.message ?? reason}).`;
                    return 1;
                }
            },
            send: (kind, address, length) => {
                if (kind === 1) error ??= decoder.decode(bytes(address, length));
                else received(kind, bytes(address, length));
                return 0;
            },
        },
    });
    memory = exports.memory;
    return call => {
        if (call(exports) !== 0) throw new Error(error ?? "The compiler stopped.");
    };
}

/**
 * Compiles every `parts`th object of a game from `part` on. `disc` has a `size` and a synchronous
 * `read(offset, bytes)` that says whether it filled the bytes. Only the first part gives `game`, and the `order` in
 * which it probably needs its regions.
 */
export async function compilePart(compiler, disc, { channel = false, part = 0, parts = 1, progress = () => {} } = {}) {
    const objects = [];
    let game, order, step = "", count = 0;
    const run = await start(compiler, {
        files: { [DISC]: disc },
        received(kind, data) {
            if (kind === STEP) step = decoder.decode(data);
            else if (kind === COUNT) count = new DataView(data.buffer, data.byteOffset, 4).getUint32(0, true);
            else if (kind === GAME) game = JSON.parse(decoder.decode(data));
            else if (kind === REGIONS) order = data.slice();
            else if (kind === OBJECT) objects.push(data.slice());
            progress({ step, done: objects.length, count });
        },
    });
    run(exports => exports.rewiind_compile(Number(channel), part, parts));
    return { game, order, objects };
}

/**
 * Links the objects of all parts and cuts the module in the two files of a Play build (docs/web.md): `start`, and `code`
 * in pieces, unless `start` has all of it.
 */
export async function finishGame(compiler, base, room, objects, order) {
    const linked = joinPieces(linkGame(base, room, objects));
    const file = bytes => ({ size: bytes.length, read: (offset, output) => { output.set(bytes.subarray(offset, offset + output.length)); return true; } });
    let begun, code;
    const run = await start(compiler, {
        files: { [MODULE]: file(linked), [ORDER]: file(order) },
        received(kind, data) {
            if (kind === START) begun = data.slice();
            else if (kind === CODE) {
                // Behind its own part comes this one of the module.
                const range = new DataView(data.buffer, data.byteOffset);
                code = [data.slice(16), linked.subarray(Number(range.getBigUint64(0, true)), Number(range.getBigUint64(8, true)))];
            }
        },
    });
    run(exports => exports.rewiind_split());
    return { start: begun, code };
}
