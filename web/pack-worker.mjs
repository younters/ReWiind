// Gets, keeps and compiles the pieces of a large game's code (docs/web.md) away from the machine, which goes on meanwhile.
import { PackQueue, PackStore, joined, readIndex, readPiece } from "./packs.mjs";

const PATIENCE_MS = 60_000;
const INDEX = "index.bin";
let begin, queue;
const messages = [];
const marked = new Promise(resolve => { begin = resolve; });

async function load({ folder, key }) {
    const room = async () => {
        const { quota, usage } = await navigator.storage.estimate();
        return quota - usage;
    };
    const store = await PackStore.open(self.caches, folder, key, room);
    const get = async (name, { high, fresh, from, end }) => {
        const response = await fetch(new URL(`${name}?v=${key}`, folder), {
            cache: fresh ? "reload" : "default", priority: high ? "high" : "low", signal: AbortSignal.timeout(PATIENCE_MS),
            headers: end ? { Range: `bytes=${from}-${end - 1}` } : {},
        });
        if (!response.ok) throw new Error(`The download returned HTTP ${response.status}`);
        return { bytes: new Uint8Array(await response.arrayBuffer()), whole: response.status !== 206 };
    };
    const readAll = async fresh => {
        const bytes = !fresh && await store.read(INDEX) || (await get(INDEX, { high: true, fresh })).bytes;
        const index = await readIndex(bytes, await marked);
        if (!store.has(INDEX)) await store.write(INDEX, bytes);
        return index;
    };
    // The first failure can come from a bad copy that the browser kept.
    const index = await readAll(false).catch(async () => {
        await store.drop(INDEX);
        return readAll(true);
    });
    return new PackQueue(index, {
        store, fetch: get, read: bytes => readPiece(bytes, index), compile: pieces => WebAssembly.compile(joined(index, pieces)),
        saves: () => !!navigator.connection?.saveData,
        tell: message => self.postMessage(message),
    });
}

function take({ want, all, ahead }) {
    if (want) queue.want(want);
    if (all) queue.all();
    if (ahead) queue.goAhead();
}

self.onmessage = async ({ data }) => {
    if (data.mark !== undefined) return begin(data.mark);
    if (!data.folder) return queue ? take(data) : messages.push(data);
    try {
        queue = await load(data);
        messages.splice(0).forEach(take);
    } catch (error) {
        self.postMessage({ failed: String(error?.message ?? error), otherBuild: !!error?.otherBuild });
    }
};
