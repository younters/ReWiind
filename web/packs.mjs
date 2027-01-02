// Gets the code of a large game (docs/web.md). It is cut into pieces, which lie in packs, a file each. The pieces that the game
// wants at the same time become one module. `PackLoader` is the machine's half and `PackQueue` that of pack-worker.mjs, so
// that nothing here holds up the machine.
import { markOf } from "./code-loader.mjs";

const LIMITS = {
    /** How many requests for wanted packs go out at the same time. A browser has six connections to a server, and one stays free of packs ahead. */
    requests: 6, ahead: 5,
    /** The bytes that come ahead in one visit. */
    most: 64e6,
    /** The bytes of code that go into the game before it gets to them, and those in one module. */
    early: 64e6, module: 4e6,
    /** The wait after a third failure, which doubles up to the other one. */
    retry: 1000, longest: 30_000,
    /** When to say that the game waits for its code. */
    late: 15_000,
};
const hex = bytes => Array.from(bytes, byte => byte.toString(16).padStart(2, "0")).join("");
const fromHex = text => Uint8Array.from(text.match(/../g) ?? [], byte => parseInt(byte, 16));
const shortMark = mark => hex(mark.split(",").slice(-16).map(Number));
const otherBuild = () => Object.assign(new Error("The game was built again in the meantime."), { otherBuild: true });

/** A pack or the index as the build wrote it, which is compressed if the build could do it. This fails if a byte is wrong: gzip has a sum. */
export async function unpacked(bytes) {
    if (bytes[0] !== 0x1f || bytes[1] !== 0x8b) return bytes;
    const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream("gzip"));
    return new Uint8Array(await new Response(stream).arrayBuffer());
}

/**
 * The index, if it is of the build with this mark. `places[piece]` is `{ pack, from, end }`, the piece's bytes in its unpacked pack, and
 * `regions[piece]` has the game's regions as pairs of a first number and a count. Piece 0 stands for the first file.
 */
export async function readIndex(bytes, mark) {
    const { head, packs, ...index } = JSON.parse(new TextDecoder().decode(await unpacked(bytes)));
    if (index.mark !== shortMark(mark)) throw otherBuild();
    const places = [undefined], sizes = [0];
    packs.forEach((pieces, at) => {
        let from = 0;
        for (const size of pieces) places.push({ pack: at + 1, from, end: from += size });
        sizes.push(from);
    });
    return { ...index, head: fromHex(head), places, sizes };
}

/** The pieces of a pack of the build of this index, one after the other. Each begins with the build's mark. */
export async function readPack(bytes, number, index) {
    const pack = await unpacked(bytes);
    if (hex(pack.subarray(0, 16)) !== index.mark) throw otherBuild();
    if (pack.length !== index.sizes[number]) throw new Error("A pack of the code has a wrong length.");
    return pack;
}

const leb = (out, value) => {
    for (; value > 127; value >>>= 7) out.push(value & 127 | 128);
    out.push(value);
};
const signed = (out, value) => {
    for (; value > 63; value >>>= 7) out.push(value & 127 | 128);
    out.push(value);
};

/**
 * One module of some pieces (`recompiler.start.Linked.piece`). Each puts its functions in the game's table. A call inside a piece names
 * its function as counted in the piece, so that what comes before is added here.
 */
export function joined(index, pieces) {
    const types = [], entries = [], hints = [], bodies = [];
    let functions = 0, hinted = 0, code = 0;
    for (const piece of pieces) {
        let at = 16;
        const number = () => {
            let value = 0, byte, shift = 0;
            do {
                byte = piece[at++];
                value |= (byte & 127) << shift;
                shift += 7;
            } while (byte > 127);
            return value >>> 0;
        };
        const first = index.shared + functions;
        for (let count = number(); count; count--) {
            const own = index.shared + functions++;
            leb(types, number());
            entries.push(0, 0x41);
            signed(entries, number());
            entries.push(0x0b, 1);
            leb(entries, own);
            const length = number();
            if (length) {
                hinted++;
                leb(hints, own);
                for (const end = at + length; at < end;) hints.push(piece[at++]);
            }
            const sites = [];
            for (let left = number(), site = 0; left; left--) sites.push(site += number());
            const from = at, size = number(), start = at;
            at = start + size;
            bodies.push({ bytes: piece.subarray(from, at), sites: sites.map(site => site + start - from), first });
            code += at - from;
        }
        if (at !== piece.length) throw new Error("A piece of the code is damaged.");
    }
    const part = (id, count, list, before = []) => {
        const inner = [...before];
        leb(inner, count);
        const size = inner.length + (list.length ?? list);
        const out = [id];
        leb(out, size);
        return [Uint8Array.from([...out, ...inner]), ...Array.isArray(list) ? [Uint8Array.from(list)] : []];
    };
    const name = new TextEncoder().encode("metadata.code.branch_hint");
    const parts = [
        index.head, ...part(3, functions, types), ...part(9, functions, entries),
        ...part(0, hinted, hints, [name.length, ...name]), ...part(10, functions, code),
    ];
    const out = new Uint8Array(parts.reduce((sum, { length }) => sum + length, code));
    let at = 0;
    for (const bytes of parts) {
        out.set(bytes, at);
        at += bytes.length;
    }
    for (const { bytes, sites, first } of bodies) {
        out.set(bytes, at);
        for (const site of sites) {
            let value = first;
            for (let i = 0; i < 5; i++) value += (bytes[site + i] & 127) * 2 ** (7 * i);
            for (let i = 0; i < 5; i++, value = Math.floor(value / 128)) out[at + site + i] = value & 127 | (i < 4 ? 128 : 0);
        }
        at += bytes.length;
    }
    return out;
}

const ROOM = 1e9;
/**
 * What the browser keeps for the next visit. `caches` is missing where the page's address is not a safe one, and then only the
 * browser's own cache has the packs. `room` gives how many bytes more the site may store.
 */
export class PackStore {
    #caches;
    #name;
    #cache;
    #folder;
    #room;
    #kept = new Set();
    #writes = 0;

    /** Opens the store for the build `key` of the game in `folder`, and removes those of its earlier builds. */
    static async open(caches, folder, key, room) {
        const store = new PackStore();
        store.#caches = caches;
        store.#folder = folder;
        store.#room = room;
        try {
            const own = `rewiind-packs ${folder} `;
            store.#name = own + key;
            store.#cache = await caches?.open(store.#name);
            for (const { url } of await store.#cache?.keys() ?? []) store.#kept.add(url.slice(url.lastIndexOf("/") + 1));
            for (const name of await caches?.keys() ?? []) if (name.startsWith(own) && name !== store.#name) await caches.delete(name);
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

    async write(name, bytes) {
        if (!this.#cache) return;
        try {
            if (this.#writes++ % 64 === 0 && await this.#room() < ROOM) return await this.#leave();
            await this.#cache?.put(new URL(name, this.#folder), new Response(bytes));
            if (this.#cache) this.#kept.add(name);
        } catch {
            await this.#leave();
        }
    }

    /** The game's saves need the room more than its code does. */
    async #leave() {
        this.#cache = undefined;
        this.#kept.clear();
        await this.#caches.delete(this.#name).catch(() => {});
    }

    async drop(name) {
        if (!this.#kept.delete(name)) return;
        await this.#cache?.delete(new URL(name, this.#folder)).catch(() => {});
    }
}

const packName = number => `${number}.bin`;
/** Packs as the browser last read them, since a game often wants several pieces of one. */
const RECENT = 64;

/**
 * `index` is that of `readIndex`. `fetch(name, { high, fresh })` gets a file's bytes from the site, `read(bytes, pack)` unpacks
 * and checks them, and `compile` makes a module of some pieces. `saves()` says whether the player asked the browser to save
 * data, and `tell` takes what the machine has to know.
 */
export class PackQueue {
    #index;
    #from;
    #limits;
    #homes;
    #here = new Set([0]);
    // The last ones first, since the game is most likely to go on near them.
    #running = [0];
    #wanted = new Set();
    #early = new Set();
    #earlyBytes = 0;
    /** The pieces that are being brought. */
    #under = new Set();
    #fails = new Map();
    /** The packs that are on their way, and how many of them the game waited for from the start. */
    #coming = new Map();
    #requests = 0;
    /** Those that came in this visit. Without a store the browser's cache has them. */
    #got = new Set();
    #recent = new Map();
    #ready = [];
    #joining = false;
    #ahead = false;
    #aheadNow = 0;
    #aheadBytes = 0;
    #aheadFails = 0;
    #aheadWaits = false;
    #late;
    #told = false;
    #ended = false;

    constructor(index, from, limits) {
        this.#index = index;
        this.#from = from;
        this.#limits = { ...LIMITS, ...limits };
        let last = 0;
        for (const own of index.regions) for (let i = 0; i < own.length; i += 2) last = Math.max(last, own[i] + own[i + 1]);
        this.#homes = new Uint32Array(last);
        index.regions.forEach((own, number) => {
            for (let i = 0; i < own.length; i += 2) this.#homes.fill(number, own[i], own[i] + own[i + 1]);
        });
    }

    /** The game got to these regions. */
    want(regions) { this.#need(regions.map(region => this.#homes[region] ?? 0)); }

    /** Brings every piece. */
    all() { this.#need(this.#index.places.keys()); }

    /** Gets the packs ahead from now on. */
    goAhead() {
        this.#ahead = true;
        this.#pump();
    }

    #need(numbers) {
        for (const number of numbers) {
            if (this.#here.has(number)) continue;
            this.#early.delete(number);
            this.#wanted.add(number);
        }
        if (this.#wanted.size && !this.#late) this.#late = setTimeout(() => this.#from.tell({ late: this.#told = true }), this.#limits.late);
        this.#settled();
        this.#pump();
    }

    #settled() {
        if (this.#wanted.size) return;
        clearTimeout(this.#late);
        this.#late = undefined;
        if (this.#told) this.#from.tell({ late: this.#told = false });
        if (this.#here.size === this.#index.places.length) this.#from.tell({ whole: true });
    }

    /** Whether the browser has the bytes of a piece. */
    #onHand(number) {
        const { pack } = this.#index.places[number];
        return this.#recent.has(pack) || this.#from.store.has(packName(pack));
    }

    #pump() {
        if (this.#ended) return;
        const packs = new Map();
        for (const number of [...this.#wanted, ...this.#early]) {
            if (this.#under.has(number) || !this.#wanted.has(number) && !this.#onHand(number)) continue;
            const { pack } = this.#index.places[number];
            packs.set(pack, [...packs.get(pack) ?? [], number]);
        }
        for (const [pack, numbers] of packs) {
            if (this.#onHand(numbers[0])) this.#bring(pack, numbers, this.#kept(pack));
            else if (this.#coming.has(pack)) this.#bring(pack, numbers, this.#coming.get(pack));
            else if (this.#requests < this.#limits.requests) {
                this.#requests++;
                this.#bring(pack, numbers, this.#get(pack, { high: true, fresh: this.#fails.has(pack) }).finally(() => this.#requests--));
            }
        }
        if (!this.#ahead || this.#aheadWaits || this.#from.saves()) return;
        while (this.#requests + this.#aheadNow < this.#limits.ahead && this.#aheadBytes < this.#limits.most) {
            const pack = this.#nearest();
            if (pack === undefined) return;
            this.#getAhead(pack);
        }
    }

    #remember(pack, bytes) {
        this.#recent.delete(pack);
        this.#recent.set(pack, bytes);
        if (this.#recent.size > RECENT) this.#recent.delete(this.#recent.keys().next().value);
        return bytes;
    }

    async #kept(pack) {
        const bytes = this.#recent.get(pack) ?? await this.#from.store.read(packName(pack));
        if (!bytes) throw new Error("The browser dropped a part of the code.");
        return this.#remember(pack, bytes);
    }

    #get(pack, options) {
        const loading = (async () => {
            const bytes = await this.#from.fetch(packName(pack), options);
            this.#got.add(pack);
            // The game does not wait for the browser's storage, but what comes ahead does, or it would keep the storage from it.
            if (options.high) this.#from.store.write(packName(pack), bytes);
            return this.#remember(pack, bytes);
        })().finally(() => this.#coming.delete(pack));
        this.#coming.set(pack, loading);
        return loading;
    }

    async #bring(pack, numbers, loading) {
        for (const number of numbers) this.#under.add(number);
        try {
            const bytes = await this.#from.read(await loading, pack);
            for (const number of numbers) {
                const { from, end } = this.#index.places[number];
                this.#ready.push({ number, piece: bytes.subarray(from, end) });
            }
        } catch (error) {
            await this.#failed(pack, numbers, error);
        }
        this.#join();
        this.#pump();
    }

    /** A pack that did not come, or is damaged, comes again past what the browser kept. */
    async #failed(pack, numbers, error) {
        const fails = (this.#fails.get(pack) ?? 0) + 1, again = () => {
            for (const number of numbers) this.#under.delete(number);
        };
        this.#fails.set(pack, fails);
        this.#recent.delete(pack);
        this.#got.delete(pack);
        await this.#from.store.drop(packName(pack));
        if (fails < 3) again();
        else if (error.otherBuild) this.#end(error);
        else setTimeout(() => {
            again();
            this.#pump();
        }, Math.min(this.#limits.retry * 2 ** (fails - 3), this.#limits.longest));
    }

    #end(error) {
        if (this.#ended) return;
        this.#ended = true;
        clearTimeout(this.#late);
        this.#from.tell({ failed: error.message, otherBuild: !!error.otherBuild });
    }

    /** Makes modules of what is ready. Meanwhile more gets ready for the next. */
    async #join() {
        if (this.#joining) return;
        this.#joining = true;
        while (this.#ready.length && !this.#ended) {
            // What the game waits for goes before what it only may need.
            this.#ready.sort((a, b) => this.#wanted.has(b.number) - this.#wanted.has(a.number));
            const some = [];
            for (let bytes = 0; this.#ready.length && (!some.length || bytes + this.#ready[0].piece.length <= this.#limits.module);) {
                some.push(this.#ready.shift());
                bytes += some.at(-1).piece.length;
            }
            try {
                const module = await this.#from.compile(some.map(own => own.piece));
                const numbers = some.map(own => own.number), wanted = numbers.filter(number => this.#wanted.delete(number));
                for (const number of numbers) {
                    this.#early.delete(number);
                    this.#under.delete(number);
                    this.#here.add(number);
                }
                this.#running.unshift(...wanted);
                this.#from.tell({ module, regions: numbers.flatMap(number => this.#index.regions[number]) });
                this.#callAhead(wanted);
            } catch (error) {
                this.#end(error);
            }
        }
        this.#joining = false;
        this.#settled();
        this.#pump();
    }

    /** What the last pieces call goes into the game as soon as the browser has it: else the game would find it call by call. */
    #callAhead(numbers) {
        for (const from of numbers) {
            for (const number of this.#index.near[from]) {
                if (this.#here.has(number) || this.#wanted.has(number) || this.#early.has(number)) continue;
                const { from: start, end } = this.#index.places[number];
                this.#earlyBytes += end - start;
                if (this.#earlyBytes > this.#limits.early) return;
                this.#early.add(number);
            }
        }
    }

    /** Only the bytes. */
    async #getAhead(pack) {
        this.#aheadNow++;
        try {
            const bytes = await this.#get(pack, { high: false });
            this.#aheadBytes += bytes.length;
            this.#aheadFails = 0;
            await this.#from.store.write(packName(pack), bytes);
        } catch {
            this.#aheadWaits = true;
            setTimeout(() => {
                this.#aheadWaits = false;
                this.#pump();
            }, Math.min(this.#limits.retry * 2 ** this.#aheadFails++, this.#limits.longest));
        }
        this.#aheadNow--;
        this.#pump();
    }

    /** The pack with the piece that has the fewest calls between it and the running ones and has to be got yet, and after those any. */
    #nearest() {
        const has = pack => this.#got.has(pack) || this.#coming.has(pack) || this.#from.store.has(packName(pack));
        const seen = new Set(this.#running);
        for (const from of seen) {
            for (const number of this.#index.near[from]) {
                if (seen.has(number)) continue;
                if (!has(this.#index.places[number].pack)) return this.#index.places[number].pack;
                seen.add(number);
            }
        }
        for (let pack = 1; pack < this.#index.sizes.length; pack++) if (!has(pack)) return pack;
        return undefined;
    }
}

/** `spawn` gives a worker of pack-worker.mjs for the game in `folder`, and `tell` gets `{ late }` and `{ failed }`. */
export class PackLoader {
    /** What came, in this order: `{ module, regions }`. Each run of the game takes all of it. */
    arrived = [];
    /** Resolves once all code is here. */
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

    /** Only code of the build with this mark, that of its first file, can come. */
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
