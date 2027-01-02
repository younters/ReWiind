// The packs of a large game's code (docs/web.md): how its pieces become modules, which come when, what the browser keeps of them, and that only those
// of the same build reach the game.
import assert from "node:assert/strict";
import { test } from "node:test";
import { gzipSync } from "node:zlib";
import { markOf } from "../web/code-loader.mjs";
import { instantiate } from "../web/machine.mjs";
import { PackLoader, PackQueue, PackStore, joined, readIndex, readPack } from "../web/packs.mjs";

const text = word => [word.length, ...new TextEncoder().encode(word)];
const section = (id, bytes) => [id, bytes.length, ...bytes];
const list = items => [items.length, ...items.flat()];
const header = mark => [0, 0x61, 0x73, 0x6d, 1, 0, 0, 0, ...section(0, [...text("rewiind.pair"), ...Array(16).fill(mark)])];
const pause = (ms = 0) => new Promise(resolve => setTimeout(resolve, ms));

/** A first file whose step calls entry 0 of the table, a function that gives 0. It notes the region that arrived last. */
function firstFile(mark) {
    const names = ["rewiind_init", "rewiind_step", "rewiind_wanted", "rewiind_settle", "rewiind_arrived", "pack.f0"];
    const bodies = [[0, 0x41, 0, 0x0b], [0, 0x41, 0, 0x11, 0, 0, 0x0b], [0, 0x23, 0, 0x0b], [0, 0x0b], [0, 0x20, 0, 0x24, 0, 0x0b], [0, 0x41, 0, 0x0b]];
    return new WebAssembly.Module(Uint8Array.from([
        ...header(mark),
        ...section(1, list([[0x60, 0, 1, 0x7f], [0x60, 0, 0], [0x60, 2, 0x7f, 0x7f, 0]])),
        ...section(3, list([[0], [0], [0], [1], [2], [0]])),
        ...section(4, list([[0x70, 1, 2, 2]])),
        ...section(5, list([[0, 1]])),
        ...section(6, list([[0x7f, 1, 0x41, 0, 0x0b]])),
        ...section(7, list([...names.map((name, at) => [...text(name), 0, at]), [...text("memory"), 2, 0], [...text("pack.table"), 1, 0]])),
        ...section(9, list([[0, 0x41, 0, 0x0b, 1, 5]])),
        ...section(10, list(bodies.map(body => [body.length, ...body]))),
    ]));
}

/** An index of the build with this mark, whose modules can also call the first file's function, which gives 0. */
const index = (number, rest) => new TextEncoder().encode(JSON.stringify({
    mark: `0${number}`.repeat(16), shared: 1, packs: [], regions: [[]], near: [[]], ...rest,
    head: Buffer.from([
        ...header(number),
        ...section(1, list([[0x60, 0, 1, 0x7f]])),
        ...section(2, list([[...text("pack"), ...text("table"), 1, 0x70, 1, 2, 2], [...text("pack"), ...text("f0"), 0, 0]])),
    ]).toString("hex"),
}));
/** For each function its entry, its hints, where its calls in the piece are, and its code. */
const piece = (number, functions) => Uint8Array.from([
    ...Array(16).fill(number),
    ...list(functions.map(([entry, hints, sites, body]) => [0, entry, hints.length, ...hints, ...list(sites.map(site => [site])), body.length, ...body])),
]);
// The first function calls the second one, which gives 1. With `other` in front, both have other numbers.
const own = number => piece(number, [
    [0, [1, 2, 1, 0], [2], [0, 0x10, 0x81, 0x80, 0x80, 0x80, 0, 0x0b]],
    [1, [], [], [0, 0x41, 1, 0x0b]],
]);
const other = piece(1, [[1, [], [], [0, 0x10, 0, 0x0b]]]);
const mark = markOf(firstFile(1));

test("pieces become a module that puts its functions where the first file has others", async () => {
    const compiled = async (number, pieces) => WebAssembly.compile(joined(await readIndex(index(number), markOf(firstFile(number))), pieces));
    const machine = await instantiate(firstFile(1), {}, {});
    assert.equal(machine.step(), false);
    const right = await compiled(1, [other, own(1)]), wrong = await compiled(2, [own(2)]);
    assert.throws(() => machine.bring([{ module: wrong, regions: [7, 1] }]), /another build/);
    assert.equal(machine.step(), false);
    assert.throws(() => machine.bring([{ module: wrong, regions: [7, 1] }, { module: right, regions: [5, 1] }]), /another build/);
    assert.equal(machine.step(), true);
    // The hint is now that of function 2, after the shared one and the other piece's.
    const [hints] = WebAssembly.Module.customSections(right, "metadata.code.branch_hint");
    assert.deepEqual([...new Uint8Array(hints)], [1, 2, 1, 2, 1, 0]);
    await assert.rejects(compiled(1, [own(1).subarray(0, 40)]));
});

test("a module holds more functions and code than one byte can count", async () => {
    const of = await readIndex(index(1), mark);
    const module = await WebAssembly.compile(joined(of, Array(3000).fill(own(1))));
    const machine = await instantiate(firstFile(1), {}, {});
    machine.bring([{ module, regions: [5, 1] }]);
    assert.equal(machine.step(), true);
});

test("files are read as the index says, compressed or not, and only those of the same build", async () => {
    const [one, two] = [own(1), own(2)], [length] = [one.length];
    for (const [zipped, way] of [[false, bytes => bytes], [true, bytes => new Uint8Array(gzipSync(bytes))]]) {
        const read = await readIndex(way(index(1, { zipped, packs: [[length], [3, 4]] })), mark);
        assert.deepEqual(read.places, [undefined, { pack: 1, from: 0, end: length }, { pack: 2, from: 0, end: 3 }, { pack: 2, from: 3, end: 7 }]);
        assert.deepEqual(read.sizes, [0, length, 7]);
        await assert.rejects(readIndex(way(index(2)), mark), { otherBuild: true });
        assert.deepEqual(await readPack(way(one), 1, read), one);
        await assert.rejects(readPack(way(one), 2, read), /wrong length/);
        await assert.rejects(readPack(way(two), 1, read), { otherBuild: true });
    }
    const damaged = new Uint8Array(gzipSync(one));
    damaged[damaged.length - 6] ^= 1;
    await assert.rejects(readPack(damaged, 1, await readIndex(index(1, { zipped: true, packs: [[length]] }), mark)));
    // A build's mark can begin like a compressed file.
    const like = Uint8Array.from([0x1f, 0x8b, ...one.subarray(2)]);
    assert.deepEqual(await readPack(like, 1, { mark: `1f8b${"01".repeat(14)}`, zipped: false, sizes: [0, length] }), like);
});

/** The browser's storage. */
function fakeCaches() {
    const all = new Map();
    return {
        all,
        async open(name) {
            if (!all.has(name)) all.set(name, new Map());
            const own = all.get(name);
            return {
                keys: async () => [...own.keys()].map(url => ({ url })),
                match: async url => own.get(String(url))?.clone(),
                put: async (url, response) => { own.set(String(url), response); },
                delete: async url => own.delete(String(url)),
            };
        },
        keys: async () => [...all.keys()],
        delete: async name => all.delete(name),
    };
}
const folder = "https://site.test/titles/one/packs/";
const openStore = (caches, key = "a", room = 1e12) => PackStore.open(caches, folder, key, async () => room);

test("the store keeps the packs of one build of each game", async () => {
    const caches = fakeCaches();
    caches.all.set("rewiind-packs https://site.test/titles/two/packs/ z", new Map());
    const store = await openStore(caches);
    await store.write("1.bin", Uint8Array.of(1, 2));
    const again = await openStore(caches);
    assert.ok(again.has("1.bin"));
    assert.deepEqual(await again.read("1.bin"), Uint8Array.of(1, 2));
    await again.drop("1.bin");
    assert.equal(await (await openStore(caches)).read("1.bin"), undefined);
    await openStore(caches, "b");
    assert.deepEqual([...caches.all.keys()].map(name => name.split("titles/")[1]), ["two/packs/ z", "one/packs/ b"]);
});

test("without storage, or with little room left, nothing is kept and nothing fails", async () => {
    for (const store of [await openStore(undefined), await openStore(fakeCaches(), "a", 1e6)]) {
        await store.write("1.bin", Uint8Array.of(1));
        assert.ok(!store.has("1.bin"));
        assert.equal(await store.read("1.bin"), undefined);
    }
});

/** Pieces 1 to 6 of 4 bytes and with a region each, 11 to 16, in three packs. The first file calls 4, which calls 6, which calls 1. */
const places = await readIndex(index(1, {
    packs: [[4, 4, 4], [4], [4, 4]], regions: [[], ...[1, 2, 3, 4, 5, 6].map(number => [10 + number, 1])], near: [[4], [], [], [], [6], [], [1]],
}), mark);
const contents = places.sizes.map((_, pack) => Uint8Array.from(places.places.flatMap((own, number) => own?.pack === pack ? Array(4).fill(number) : [])));

/** A queue with a site. `answer` can give other bytes or an error. */
async function site({ answer = (_, bytes) => bytes, store, saves = () => false, limits } = {}) {
    const asked = [], told = [];
    let under = 0, most = 0;
    const queue = new PackQueue(places, {
        store: store ?? await openStore(fakeCaches()), saves, tell: message => told.push(message),
        fetch: async (name, options) => {
            const pack = parseInt(name);
            asked.push({ pack, ...options });
            most = Math.max(most, ++under);
            await pause(2);
            under--;
            const bytes = answer(asked.length, contents[pack]);
            if (bytes instanceof Error) throw bytes;
            return bytes;
        },
        read: async (bytes, pack) => {
            if (bytes[0] === 99) throw Object.assign(new Error("built again"), { otherBuild: true });
            if (Buffer.compare(bytes, contents[pack])) throw new Error("damaged");
            return bytes;
        },
        compile: async pieces => `module ${pieces.map(own => own[0])}`,
    }, { requests: 2, ahead: 1, retry: 1, longest: 4, late: 1000, ...limits });
    const got = () => asked.map(({ pack }) => pack);
    const came = () => told.filter(own => own.module).flatMap(own => own.regions.filter((_, at) => at % 2 === 0)).sort();
    /** Until nothing has happened for a while, which is longer than the queue ever waits here. */
    const idle = async () => {
        for (let calm = 0, seen; calm < 4; calm++) {
            await pause(5);
            const now = asked.length + told.length;
            if (now !== seen || under) calm = -1;
            seen = now;
        }
    };
    return { queue, asked, got, told, most: () => most, came, idle };
}

test("the packs of wanted pieces come at the same time up to a limit, each only once, and only what was wanted goes in", async () => {
    const own = await site();
    own.queue.want([12, 15, 12]);
    own.queue.want([15, 11, 14]);
    assert.deepEqual(own.got(), [1, 3]);
    await own.idle();
    assert.deepEqual(own.got(), [1, 3, 2]);
    assert.equal(own.most(), 2);
    // Piece 14 calls 16, which is here.
    assert.deepEqual(own.came(), [11, 12, 14, 15, 16]);
    assert.ok(own.asked.every(({ high }) => high));
    own.queue.want([13]);
    await own.idle();
    assert.equal(own.asked.length, 3);
});

test("the others come ahead, the nearest first, and are not put in", async () => {
    const own = await site();
    own.queue.goAhead();
    await own.idle();
    assert.deepEqual(own.got(), [2, 3, 1]);
    assert.equal(own.most(), 1);
    assert.deepEqual(own.came(), []);
    assert.ok(own.asked.every(({ high }) => !high));
});

test("what a wanted piece calls goes in as soon as it is here, up to a limit", async () => {
    for (const [early, came] of [[8, [14, 16]], [3, [14]]]) {
        const own = await site({ limits: { early } });
        own.queue.want([14]);
        await own.idle();
        // Nothing is asked for because of that.
        assert.deepEqual(own.got(), [2]);
        assert.deepEqual(own.came(), [14]);
        own.queue.goAhead();
        await own.idle();
        assert.deepEqual(own.got(), [2, 3, 1]);
        assert.deepEqual(own.came(), came);
    }
});

test("a wanted piece goes before the packs ahead, and waits for its pack if that is under way", async () => {
    const own = await site();
    own.queue.goAhead();
    own.queue.want([14, 12]);
    assert.deepEqual(own.got(), [2, 1]);
    await own.idle();
    assert.deepEqual(own.got(), [2, 1, 3]);
    assert.deepEqual(own.came(), [12, 14, 16]);
});

test("a wanted pack is asked for at once however many come ahead, and no more come ahead meanwhile", async () => {
    const own = await site({ limits: { ahead: 2 } });
    own.queue.goAhead();
    own.queue.want([12]);
    assert.deepEqual(own.asked.map(({ pack, high }) => [pack, high]), [[2, false], [3, false], [1, true]]);
    const busy = await site({ limits: { ahead: 2 } });
    busy.queue.want([12, 14]);
    busy.queue.goAhead();
    assert.deepEqual(busy.got(), [1, 2]);
});

test("only so much comes ahead in a visit, and the rest when it is wanted", async () => {
    for (const [ahead, most, got] of [[1, 5, [2, 3]], [2, 4, [2, 3]]]) {
        const own = await site({ limits: { ahead, most } });
        own.queue.goAhead();
        await own.idle();
        assert.deepEqual(own.got(), got);
        own.queue.want([12]);
        await own.idle();
        assert.deepEqual(own.got(), [...got, 1]);
        assert.deepEqual(own.came(), [12]);
    }
});

test("what comes ahead waits for the browser's storage, and a wanted pack does not", async () => {
    const store = await openStore(fakeCaches());
    store.write = () => new Promise(() => {});
    const own = await site({ store });
    own.queue.goAhead();
    await own.idle();
    assert.deepEqual(own.got(), [2]);
    own.queue.want([12]);
    await own.idle();
    assert.deepEqual(own.came(), [12]);
});

test("the game goes on when the browser refuses to keep a pack", async () => {
    const caches = fakeCaches();
    const { open } = caches;
    let puts = 0;
    caches.open = async name => {
        const own = await open(name);
        return { ...own, put: async (...entry) => {
            if (puts++) throw new DOMException("full", "QuotaExceededError");
            return own.put(...entry);
        } };
    };
    const own = await site({ store: await openStore(caches) });
    own.queue.all();
    await own.idle();
    // The room is for the game's saves.
    assert.equal(caches.all.size, 0);
    assert.deepEqual(own.came(), [11, 12, 13, 14, 15, 16]);
    assert.deepEqual(own.told.at(-1), { whole: true });
    assert.deepEqual(own.got().sort(), [1, 2, 3]);
});

test("nothing comes ahead while the player saves data", async () => {
    const own = await site({ saves: () => true });
    own.queue.goAhead();
    own.queue.want([12]);
    await own.idle();
    assert.deepEqual(own.got(), [1]);
});

test("a second visit asks for nothing that the first one got", async () => {
    const caches = fakeCaches();
    const first = await site({ store: await openStore(caches) });
    first.queue.goAhead();
    await first.idle();
    const second = await site({ store: await openStore(caches) });
    second.queue.all();
    await second.idle();
    assert.deepEqual(second.got(), []);
    assert.deepEqual(second.came(), [11, 12, 13, 14, 15, 16]);
    assert.deepEqual(second.told.at(-1), { whole: true });
});

test("a pack that fails comes again past the browser's copy, later and later, and the player learns of a long wait", async () => {
    for (const bad of [() => new Error("offline"), bytes => bytes.map(() => 0), bytes => bytes.slice(1)]) {
        const own = await site({ answer: (count, bytes) => count < 4 ? bad(bytes) : bytes, limits: { late: 3 } });
        own.queue.want([12]);
        await own.idle();
        assert.deepEqual(own.asked.map(({ fresh }) => fresh), [false, true, true, true]);
        assert.deepEqual(own.told.map(({ module, ...rest }) => module ?? rest), [{ late: true }, "module 2", { late: false }]);
    }
});

test("failures ahead are tried again without a word", async () => {
    const own = await site({ answer: (count, bytes) => count < 4 ? new Error("offline") : bytes });
    own.queue.goAhead();
    await own.idle();
    assert.deepEqual([...new Set(own.asked.map(({ pack }) => pack))].sort(), [1, 2, 3]);
    assert.deepEqual(own.told, []);
});

test("what the browser kept is got again if it is damaged, and another build on the site ends it", async () => {
    const store = await openStore(fakeCaches());
    await store.write("1.bin", Uint8Array.from([1, 1, 1, 1, 2, 0, 2, 2, 3, 3, 3, 3]));
    const mended = await site({ store });
    mended.queue.want([12]);
    await mended.idle();
    assert.deepEqual(mended.got(), [1]);
    assert.deepEqual(mended.came(), [12]);
    assert.deepEqual(await store.read("1.bin"), contents[1]);
    const gone = await site({ answer: (_, bytes) => bytes.map(() => 99) });
    gone.queue.goAhead();
    gone.queue.want([12]);
    await gone.idle();
    assert.deepEqual(gone.told, [{ failed: "built again", otherBuild: true }]);
});

test("the machine's half asks for each region once, and says when all is here or nothing more comes", async () => {
    const posted = [], told = [];
    let ended = 0;
    const worker = { postMessage: message => posted.push(message), terminate: () => { ended++; } };
    const loader = new PackLoader(() => worker, { folder, key: "a" }, message => told.push(message));
    loader.belongTo("1");
    loader.want([3, 4]);
    loader.want([4]);
    loader.want([4, 5]);
    assert.deepEqual(posted, [{ folder, key: "a" }, { mark: "1" }, { want: [3, 4] }, { want: [5] }]);
    worker.onmessage({ data: { module: "one", regions: [3, 1] } });
    worker.onmessage({ data: { late: true } });
    const whole = loader.wantAll();
    worker.onmessage({ data: { whole: true } });
    await whole;
    assert.equal(loader.arrived.length, 1);
    assert.equal(ended, 1);
    const other = new PackLoader(() => worker, {}, message => told.push(message));
    worker.onmessage({ data: { failed: "built again", otherBuild: true } });
    await assert.rejects(other.wantAll(), /built again/);
    assert.ok(other.failed);
    assert.deepEqual(told, [{ late: true }, { failed: "built again", otherBuild: true }]);
});
