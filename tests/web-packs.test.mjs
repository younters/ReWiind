// The packs of a large game's code (docs/web.md): how its pieces become modules, which come when, what the browser keeps of them, and that only those
// of the same build reach the game.
import assert from "node:assert/strict";
import { test } from "node:test";
import { gzipSync } from "node:zlib";
import { markOf } from "../web/code-loader.mjs";
import { instantiate } from "../web/machine.mjs";
import { PackLoader, PackQueue, PackStore, joined, readIndex, readPiece } from "../web/packs.mjs";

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

test("files are read compressed or not, and only those of the same build", async () => {
    for (const way of [bytes => bytes, bytes => new Uint8Array(gzipSync(bytes))]) {
        const read = await readIndex(way(index(1, { packs: [[3, 4], [5]] })), mark);
        assert.deepEqual(read.places, [undefined, { pack: 1, from: 0, end: 3 }, { pack: 1, from: 3, end: 7 }, { pack: 2, from: 0, end: 5 }]);
        assert.deepEqual(read.sizes, [0, 7, 5]);
        await assert.rejects(readIndex(way(index(2)), mark), { otherBuild: true });
        assert.deepEqual(await readPiece(way(own(1)), read), own(1));
        await assert.rejects(readPiece(way(own(2)), read), { otherBuild: true });
    }
    const damaged = new Uint8Array(gzipSync(own(1)));
    damaged[damaged.length - 6] ^= 1;
    await assert.rejects(readPiece(damaged, await readIndex(index(1), mark)));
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
                put: async (url, response) => {
                    // As a browser does.
                    if (response.status === 206) throw new TypeError("Partial response");
                    own.set(String(url), response);
                },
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

/** A queue with a site that gives parts of files if `ranges`. `answer` can give other bytes or an error. */
async function site({ answer = (_, bytes) => bytes, ranges = true, store, saves = () => false, limits } = {}) {
    const asked = [], told = [];
    let now = 0, most = 0;
    const queue = new PackQueue(places, {
        store: store ?? await openStore(fakeCaches()), saves, tell: message => told.push(message),
        fetch: async (name, options) => {
            const pack = parseInt(name), whole = !ranges || options.end === undefined;
            asked.push({ pack, ...options });
            most = Math.max(most, ++now);
            await pause(2);
            now--;
            const bytes = answer(asked.length, whole ? contents[pack] : contents[pack].slice(options.from, options.end), asked.at(-1));
            if (bytes instanceof Error) throw bytes;
            return { bytes, whole };
        },
        read: async bytes => {
            if (bytes[0] === 99) throw Object.assign(new Error("built again"), { otherBuild: true });
            if (bytes.length !== 4 || bytes.some(byte => byte !== bytes[0] || !byte)) throw new Error("damaged");
            return bytes;
        },
        compile: async pieces => `module ${pieces.map(own => own[0])}`,
    }, { wanted: 8, ahead: 2, gap: 0, retry: 1, longest: 4, late: 1000, ...limits });
    /** The requests as pack, first byte and end, without the last two for a whole pack. */
    const got = () => asked.map(({ pack, from, end }) => end === undefined ? [pack] : [pack, from, end]);
    const came = () => told.filter(own => own.module).flatMap(own => own.regions.filter((_, at) => at % 2 === 0)).sort();
    return { queue, asked, got, told, most: () => most, came };
}

test("wanted pieces come all at once, each only once, and by the region", async () => {
    const own = await site();
    own.queue.want([12, 15, 12]);
    own.queue.want([15, 14]);
    await pause(20);
    assert.deepEqual(own.got(), [[1, 4, 8], [3, 0, 4], [2, 0, 4]]);
    assert.equal(own.most(), 3);
    assert.deepEqual(own.came(), [12, 14, 15]);
    assert.ok(own.asked.every(({ high }) => high));
});

test("wanted pieces that are close together come in one request", async () => {
    for (const [regions, gap, got] of [[[12, 11], 0, [[1, 0, 8]]], [[11, 13], 0, [[1, 0, 4], [1, 8, 12]]], [[11, 13], 4, [[1, 0, 12]]]]) {
        const own = await site({ limits: { gap } });
        own.queue.want(regions);
        await pause(20);
        assert.deepEqual(own.got(), got);
        assert.deepEqual(own.came(), regions.sort());
    }
});

test("from a server that gives only whole files, the rest of a pack is kept too", async () => {
    const own = await site({ ranges: false });
    own.queue.want([12]);
    await pause(20);
    own.queue.want([13]);
    await pause(20);
    assert.deepEqual(own.got(), [[1, 4, 8]]);
    assert.deepEqual(own.came(), [12, 13]);
});

test("whole packs come ahead, the nearest first and two at a time, and are not put in", async () => {
    const own = await site();
    own.queue.goAhead();
    await pause(50);
    assert.deepEqual(own.got(), [[2], [3], [1]]);
    assert.equal(own.most(), 2);
    assert.deepEqual(own.came(), []);
    assert.ok(own.asked.every(({ high }) => !high));
});

test("what a wanted piece calls goes in with it if it is here, up to a limit", async () => {
    for (const [early, came] of [[1000, [14, 16]], [10, [14]]]) {
        const own = await site({ limits: { early } });
        own.queue.want([14]);
        await pause(20);
        // Nothing is asked for because of that.
        assert.deepEqual(own.got(), [[2, 0, 4]]);
        const later = await site({ limits: { early } });
        later.queue.goAhead();
        await pause(50);
        later.queue.want([14]);
        await pause(20);
        assert.deepEqual(later.came(), came);
        assert.equal(later.asked.length, 3);
    }
});

test("a wanted piece goes before the packs ahead, and waits for its pack if that is under way", async () => {
    const own = await site();
    own.queue.goAhead();
    own.queue.want([15, 12]);
    await pause(1);
    assert.deepEqual(own.got(), [[2], [3], [1, 4, 8]]);
    await pause(50);
    assert.deepEqual(own.got(), [[2], [3], [1, 4, 8], [1]]);
    assert.deepEqual(own.came(), [12, 15]);
});

test("nothing comes ahead while the player saves data", async () => {
    const own = await site({ saves: () => true });
    own.queue.goAhead();
    own.queue.want([12]);
    await pause(20);
    assert.deepEqual(own.got(), [[1, 4, 8]]);
});

test("a second visit asks for nothing that the first one got", async () => {
    const caches = fakeCaches();
    const first = await site({ store: await openStore(caches) });
    first.queue.want([12]);
    await pause(20);
    const second = await site({ store: await openStore(caches) });
    second.queue.want([12]);
    await pause(20);
    assert.deepEqual(second.came(), [12]);
    assert.deepEqual(second.got(), []);
    second.queue.goAhead();
    await pause(50);
    const third = await site({ store: await openStore(caches) });
    third.queue.all();
    await pause(20);
    assert.deepEqual(third.got(), []);
    assert.deepEqual(third.came(), [11, 12, 13, 14, 15, 16]);
    assert.deepEqual(third.told.at(-1), { whole: true });
});

test("a piece that fails comes again past the browser's copy, then with its whole pack, and the player learns of a long wait", async () => {
    for (const bad of [() => new Error("offline"), bytes => bytes.map(() => 0), bytes => bytes.slice(1)]) {
        const own = await site({ answer: (count, bytes) => count < 4 ? bad(bytes) : bytes, limits: { late: 3 } });
        own.queue.want([12]);
        await pause(60);
        assert.deepEqual(own.asked.map(({ fresh }) => fresh), [false, true, true, true]);
        assert.deepEqual(own.got(), [[1, 4, 8], [1, 4, 8], [1], [1]]);
        assert.deepEqual(own.told.map(({ module, ...rest }) => module ?? rest), [{ late: true }, "module 2", { late: false }]);
    }
});

test("of several pieces, only the damaged one comes again", async () => {
    const own = await site({ answer: (count, bytes) => count === 1 ? Uint8Array.of(1, 1, 1, 1, 2, 0, 2, 2) : bytes });
    own.queue.want([11, 12]);
    await pause(20);
    assert.deepEqual(own.got(), [[1, 0, 8], [1, 4, 8]]);
    assert.deepEqual(own.came(), [11, 12]);
});

test("failures ahead are tried again without a word", async () => {
    const own = await site({ answer: (count, bytes) => count < 4 ? new Error("offline") : bytes });
    own.queue.goAhead();
    await pause(80);
    assert.deepEqual([...new Set(own.asked.map(({ pack }) => pack))].sort(), [1, 2, 3]);
    assert.deepEqual(own.told, []);
});

test("what the browser kept is got again if it is damaged, and another build on the site ends it", async () => {
    for (const [name, bytes] of [["1.bin", Uint8Array.from([1, 1, 1, 1, 99, 99, 99, 99, 3, 3, 3, 3])], ["2.piece", Uint8Array.of(2, 2, 0, 2)]]) {
        const store = await openStore(fakeCaches());
        await store.write(name, bytes);
        const mended = await site({ store });
        mended.queue.want([12]);
        await pause(20);
        assert.deepEqual(mended.got(), [[1, 4, 8]]);
        assert.deepEqual(mended.came(), [12]);
        assert.deepEqual(await store.read("2.piece"), Uint8Array.of(2, 2, 2, 2));
    }
    const gone = await site({ answer: (_, bytes) => bytes.map(() => 99) });
    gone.queue.goAhead();
    gone.queue.want([12]);
    await pause(40);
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
