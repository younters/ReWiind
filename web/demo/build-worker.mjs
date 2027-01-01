// Builds a dropped game in the browser and keeps it there (docs/web-demo.md). Nothing leaves this computer.
//   in:  { file, keepDisc }    out: { step, part }, then { game, size } or { error }
import { compilePart, finishGame } from "../compile-game.mjs";

const BLOCK = 1 << 20, BLOCKS = 24, PIECE = 8 << 20;
const encoder = new TextEncoder();
let told;
const tell = (step, part) => {
    const now = `${step} ${part === undefined ? "" : Math.floor(part * 100)}`;
    if (now !== told) postMessage({ step, part });
    told = now;
};
const hex = async bytes => Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes instanceof Blob ? await bytes.arrayBuffer() : bytes)), own => own.toString(16).padStart(2, "0")).join("");

/** Reads the file at once, as the compiler wants it. Most reads are small and near the last ones. */
function discOf(file) {
    const reader = new FileReaderSync();
    const kept = new Map();
    const block = index => {
        let bytes = kept.get(index);
        if (bytes) kept.delete(index);
        else bytes = new Uint8Array(reader.readAsArrayBuffer(file.slice(index * BLOCK, (index + 1) * BLOCK)));
        kept.set(index, bytes);
        if (kept.size > BLOCKS) kept.delete(kept.keys().next().value);
        return bytes;
    };
    return {
        size: file.size,
        read(offset, output) {
            if (offset + output.length > file.size) return false;
            if (output.length >= 4 * BLOCK) {
                output.set(new Uint8Array(reader.readAsArrayBuffer(file.slice(offset, offset + output.length))));
                return true;
            }
            for (let at = 0; at < output.length;) {
                const from = offset + at, start = from % BLOCK;
                const part = block((from - start) / BLOCK).subarray(start, start + output.length - at);
                output.set(part, at);
                at += part.length;
            }
            return true;
        },
    };
}

/** Writes `parts` as one file of `folder`. A failure leaves no file. */
async function keep(folder, name, parts, wrote = () => {}) {
    const handle = await folder.getFileHandle(name, { create: true });
    const access = await handle.createSyncAccessHandle();
    let at = 0;
    try {
        access.truncate(0);
        for await (const bytes of parts) {
            if (access.write(bytes, { at }) !== bytes.length) throw new DOMException("", "QuotaExceededError");
            wrote(at += bytes.length);
        }
        access.flush();
    } catch (error) {
        access.close();
        await folder.removeEntry(name).catch(() => {});
        throw error;
    }
    access.close();
}

function* pieces(file) {
    const reader = new FileReaderSync();
    for (let at = 0; at < file.size; at += PIECE) yield new Uint8Array(reader.readAsArrayBuffer(file.slice(at, at + PIECE)));
}

async function isChannel(file) {
    // The size and kind of a WAD's header.
    const head = new Uint8Array(await file.slice(0, 6).arrayBuffer());
    return head.length === 6 && head[2] === 0 && head[3] === 0x20 && head[4] === 0x49 && head[5] === 0x73;
}

async function fetched(name) {
    const response = await fetch(new URL(name, import.meta.url));
    if (!response.ok) throw new Error(`The site did not send ${name} (${response.status}).`);
    return response;
}

const gigabytes = bytes => `${(bytes / 1e9).toFixed(1)} GB`;

async function build(file, keepDisc) {
    tell("Getting the compiler");
    const [facts, compiler, base] = await Promise.all([
        fetched("build.json").then(own => own.json()),
        fetched("compiler.wasm").then(own => own.arrayBuffer()).then(own => WebAssembly.compile(own)),
        fetched("base.wasm").then(own => own.arrayBuffer()).then(own => new Uint8Array(own)),
    ]);
    const folder = await (await navigator.storage.getDirectory()).getDirectoryHandle("rewiind-games", { create: true });
    const { usage = 0, quota = Infinity } = await navigator.storage.estimate();
    // The built game takes up to about 300 MB.
    const wanted = (keepDisc ? file.size : 0) + 3e8;
    if (quota - usage < wanted) {
        throw new Error(`Not enough browser storage: this game needs ${gigabytes(wanted)} and ${gigabytes(Math.max(0, quota - usage))} is free.`);
    }

    const { game, order, objects } = await compilePart(compiler, discOf(file), {
        channel: await isChannel(file),
        progress: ({ step, done, count }) => tell(step, count ? done / count : undefined),
    });
    tell("Linking the game");
    const { start, code: whole } = await finishGame(compiler, base, facts, objects, order);
    objects.length = 0;

    const { key, code, platform, banner, ...identity } = game;
    const manifest = {
        ...identity, fastFloat: false, gpu: true, graphics: facts.graphics, handle: key, playStart: await hex(start),
        playCode: whole && await hex(new Blob(whole)), play: true, site: true,
    };
    tell("Saving the game");
    await keep(folder, `build-${key}-start.wasm`, [start]);
    if (whole) await keep(folder, `build-${key}-code.wasm`, whole);
    await keep(folder, `build-${key}.json`, [encoder.encode(JSON.stringify(manifest))]);
    // Earlier versions of the site kept one file.
    await folder.removeEntry(`build-${key}.wasm`).catch(() => {});
    if (keepDisc) await keep(folder, `title-${key}`, pieces(file), at => tell("Saving the disc", at / file.size));
    return { game, version: facts.version };
}

self.onmessage = async ({ data }) => {
    try {
        postMessage(await build(data.file, data.keepDisc));
    } catch (error) {
        const full = error?.name === "QuotaExceededError";
        postMessage({ error: full ? "The browser's storage is full. Remove a game or free some disk space." : String(error?.message ?? error) });
    }
};
