// Gets the code of a large game in packs (docs/web.md): those that the game wants now, and the others ahead of it.
// `PackLoader` is the machine's half and `PackQueue` that of pack-worker.mjs, so that nothing here holds up the machine.
import { markOf } from "./code-loader.mjs";

const LIMITS = {
    /** How many wanted packs come at the same time, and how many ahead. */
    wanted: 8, ahead: 2,
    /** The wait after a second failure, which doubles up to the other one. */
    retry: 1000, longest: 30_000,
    /** When to say that the game waits for its code. */
    late: 15_000,
};
const hex = mark => mark.split(",").slice(-16).map(byte => Number(byte).toString(16).padStart(2, "0")).join("");
const otherBuild = () => Object.assign(new Error("The game was built again in the meantime."), { otherBuild: true });

/** A pack or the index as the build wrote it, which is compressed if the build could do it. */
export async function unpacked(bytes) {
    if (bytes[0] !== 0x1f || bytes[1] !== 0x8b) return bytes;
    const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream("gzip"));
    return new Uint8Array(await new Response(stream).arrayBuffer());
}

/** The index, if it is of the build with this mark. */
export async function readIndex(bytes, mark) {
    const index = JSON.parse(new TextDecoder().decode(await unpacked(bytes)));
    if (index.mark !== hex(mark)) throw otherBuild();
    return index.packs;
}

/** The module of a pack, if it is of the build with this mark. */
export async function readPack(bytes, mark) {
    const module = await WebAssembly.compile(await unpacked(bytes));
    if (markOf(module) !== mark) throw otherBuild();
    return module;
}

const ROOM = 1e9;
/**
 * The packs that the browser keeps for the next visit. `caches` is missing where the page's address is not a safe one,
 * and then only the browser's own cache has them. `room` gives how many bytes more the site may store.
 */
export class PackStore {
    #cache;
    #folder;
    #room;
    #kept = new Set();
    #writes = 0;

    /** Opens the store for the build `key` of the game in `folder`, and removes those of its earlier builds. */
    static async open(caches, folder, key, room) {
        const store = new PackStore();
        store.#folder = folder;
        store.#room = room;
        try {
            const own = `rewiind-packs ${folder} `;
            store.#cache = await caches?.open(own + key);
            for (const { url } of await store.#cache?.keys() ?? []) store.#kept.add(url.slice(url.lastIndexOf("/") + 1));
            for (const name of await caches?.keys() ?? []) if (name.startsWith(own) && name !== own + key) await caches.delete(name);
        } catch {
            store.#cache = undefined;
        }
        return store;
    }

    has(name) { return this.#kept.has(name); }

    async read(name) {
        try {
            const response = this.has(name) && await this.#cache?.match(new URL(name, this.#folder));
            return response ? new Uint8Array(await response.arrayBuffer()) : undefined;
        } catch {
            return undefined;
        }
    }

    /** The game's saves need the room more than its code does. */
    async write(name, bytes) {
        if (!this.#cache) return;
        try {
            if (this.#writes++ % 64 === 0 && await this.#room() < ROOM) this.#cache = undefined;
            await this.#cache?.put(new URL(name, this.#folder), new Response(bytes));
            if (this.#cache) this.#kept.add(name);
        } catch {
            this.#cache = undefined;
        }
    }

    async drop(name) {
        this.#kept.delete(name);
        await this.#cache?.delete(new URL(name, this.#folder)).catch(() => {});
    }
}

const nameOf = number => `${number}.bin`;

/**
 * `packs` is the index. `fetch(name, { high, fresh })` gets a file from the site, `compile` makes a module of its bytes,
 * `saves()` says whether the player asked the browser to save data, and `tell` takes what the machine has to know.
 */
export class PackQueue {
    #packs;
    #from;
    #limits;
    #homes;
    #here = new Set([0]);
    // The last one first, since the game is most likely to go on near it.
    #running = [0];
    #wanted = new Set();
    #bringing = new Set();
    #coming = new Map();
    /** Those that were got ahead in this visit. Without a store the browser's cache has them. */
    #got = new Set();
    #ahead = false;
    #aheadFails = 0;
    #aheadWaits = false;
    #late;
    #told = false;
    #ended = false;

    constructor(packs, from, limits = LIMITS) {
        this.#packs = packs;
        this.#from = from;
        this.#limits = limits;
        let last = 0;
        for (const { regions } of packs) for (let i = 0; i < regions.length; i += 2) last = Math.max(last, regions[i] + regions[i + 1]);
        this.#homes = new Uint16Array(last);
        packs.forEach(({ regions }, number) => {
            for (let i = 0; i < regions.length; i += 2) this.#homes.fill(number, regions[i], regions[i] + regions[i + 1]);
        });
    }

    /** The game got to these regions. */
    want(regions) { this.#need(regions.map(region => this.#homes[region] ?? 0)); }

    /** Brings every pack. */
    all() { this.#need(this.#packs.keys()); }

    /** Gets the other packs ahead from now on. */
    goAhead() {
        this.#ahead = true;
        this.#pump();
    }

    #need(numbers) {
        for (const number of numbers) if (!this.#here.has(number)) this.#wanted.add(number);
        if (this.#wanted.size && !this.#late) this.#late = setTimeout(() => this.#from.tell({ late: this.#told = true }), this.#limits.late);
        this.#settled();
        this.#pump();
    }

    #settled() {
        if (this.#wanted.size) return;
        clearTimeout(this.#late);
        this.#late = undefined;
        if (this.#told) this.#from.tell({ late: this.#told = false });
        if (this.#here.size === this.#packs.length) this.#from.tell({ whole: true });
    }

    #pump() {
        if (this.#ended) return;
        for (const number of this.#wanted) {
            if (this.#bringing.size >= this.#limits.wanted) return;
            if (!this.#bringing.has(number)) this.#bring(number);
        }
        if (this.#wanted.size || !this.#ahead || this.#aheadWaits) return;
        while (this.#coming.size < this.#limits.ahead && !this.#from.saves()) {
            const number = this.#nearest();
            if (number === undefined) return;
            this.#getAhead(number);
        }
    }

    #load(number, options) {
        const loading = this.#from.store.read(nameOf(number)).then(async kept => {
            if (kept) return kept;
            const bytes = await this.#from.fetch(nameOf(number), options);
            await this.#from.store.write(nameOf(number), bytes);
            this.#got.add(number);
            return bytes;
        }).finally(() => this.#coming.delete(number));
        this.#coming.set(number, loading);
        return loading;
    }

    async #bring(number) {
        this.#bringing.add(number);
        for (let fails = 0; !this.#ended;) {
            try {
                const module = await this.#from.compile(await (this.#coming.get(number) ?? this.#load(number, { high: true, fresh: fails > 0 })));
                this.#wanted.delete(number);
                this.#here.add(number);
                this.#running.unshift(number);
                this.#from.tell({ module, regions: this.#packs[number].regions });
                break;
            } catch (error) {
                await this.#from.store.drop(nameOf(number));
                // The first failure can come from a bad copy that the browser kept.
                if (fails++ === 0) continue;
                if (error.otherBuild) {
                    this.#ended = true;
                    clearTimeout(this.#late);
                    this.#from.tell({ failed: error.message, otherBuild: true });
                    return;
                }
                await new Promise(resolve => setTimeout(resolve, Math.min(this.#limits.retry * 2 ** (fails - 2), this.#limits.longest)));
            }
        }
        this.#bringing.delete(number);
        this.#settled();
        this.#pump();
    }

    /** Only the bytes: a pack is compiled when the game gets to it. */
    async #getAhead(number) {
        try {
            await this.#load(number, { high: false, fresh: false });
            this.#aheadFails = 0;
        } catch {
            this.#aheadWaits = true;
            setTimeout(() => {
                this.#aheadWaits = false;
                this.#pump();
            }, Math.min(this.#limits.retry * 2 ** this.#aheadFails++, this.#limits.longest));
        }
        this.#pump();
    }

    /** The pack with the fewest calls between it and the running ones that has to be got yet, and after those any. */
    #nearest() {
        const has = number => this.#here.has(number) || this.#got.has(number) || this.#coming.has(number) || this.#from.store.has(nameOf(number));
        const seen = new Set(this.#running);
        for (const from of seen) {
            for (const number of this.#packs[from].near) {
                if (!seen.has(number) && !has(number)) return number;
                seen.add(number);
            }
        }
        for (let number = 1; number < this.#packs.length; number++) if (!has(number)) return number;
        return undefined;
    }
}

/** `spawn` gives a worker of pack-worker.mjs for the game in `folder`, and `tell` gets `{ late }` and `{ failed }`. */
export class PackLoader {
    /** What came, in this order: `{ module, regions }`. Each run of the game takes all of it. */
    arrived = [];
    /** Resolves once all packs are here. */
    whole;
    mark;
    failed = false;
    #worker;
    #asked = new Set();
    #all = false;

    constructor(spawn, address, tell) {
        this.#worker = spawn();
        this.whole = new Promise((resolve, reject) => {
            const fail = (message, other) => {
                if (this.failed) return;
                this.failed = true;
                this.#worker.terminate();
                reject(new Error(message));
                tell({ failed: message, otherBuild: other });
            };
            this.#worker.onmessage = ({ data }) => {
                if (data.module) this.arrived.push(data);
                else if (data.whole) {
                    resolve();
                    this.#worker.terminate();
                } else if (data.failed) fail(data.failed, data.otherBuild);
                else tell(data);
            };
            this.#worker.onmessageerror = () => fail("The browser could not hand it over.");
            this.#worker.onerror = event => {
                event.preventDefault?.();
                fail(event.message || "Its worker did not start.");
            };
        });
        this.whole.catch(() => {});
        this.#worker.postMessage(address);
    }

    /** Only packs of the build with this mark, that of its first file, can come. */
    belongTo(mark) {
        if (this.mark === undefined) this.#worker.postMessage({ mark: this.mark = mark });
    }

    want(regions) {
        const more = regions.filter(region => !this.#asked.has(region));
        if (!more.length) return;
        for (const region of more) this.#asked.add(region);
        this.#worker.postMessage({ want: more });
    }

    wantAll() {
        if (!this.#all) this.#worker.postMessage({ all: this.#all = true });
        return this.whole;
    }

    goAhead() { this.#worker.postMessage({ ahead: true }); }

    close() { this.#worker.terminate(); }
}
