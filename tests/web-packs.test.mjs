// The packs of a large game's code (docs/web.md): which comes when, what the browser keeps of them, and that only those
// of the same build reach the game.
import assert from "node:assert/strict";
import { test } from "node:test";
import { gzipSync } from "node:zlib";
import { markOf } from "../web/code-loader.mjs";
import { instantiate } from "../web/machine.mjs";
import { PackLoader, PackQueue, PackStore, readIndex, readPack } from "../web/packs.mjs";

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
        ...section(4, list([[0x70, 1, 1, 1]])),
        ...section(5, list([[0, 1]])),
        ...section(6, list([[0x7f, 1, 0x41, 0, 0x0b]])),
        ...section(7, list([...names.map((name, at) => [...text(name), 0, at]), [...text("memory"), 2, 0], [...text("pack.table"), 1, 0]])),
        ...section(9, list([[0, 0x41, 0, 0x0b, 1, 5]])),
        ...section(10, list(bodies.map(body => [body.length, ...body]))),
    ]));
}

/** A pack with a function for entry 0 that gives 1. */
const pack = mark => Uint8Array.from([
    ...header(mark),
    ...section(1, list([[0x60, 0, 1, 0x7f]])),
    ...section(2, list([[...text("pack"), ...text("table"), 1, 0x70, 1, 1, 1]])),
    ...section(3, list([[0]])),
    ...section(9, list([[0, 0x41, 0, 0x0b, 1, 0]])),
    ...section(10, list([[4, 0, 0x41, 1, 0x0b]])),
]);
const mark = markOf(firstFile(1));

test("a pack puts its functions where the first file has others, and its regions arrive", async () => {
    const machine = await instantiate(firstFile(1), {}, {});
    assert.equal(machine.step(), false);
    const [own, other] = await Promise.all([1, 2].map(number => WebAssembly.compile(pack(number))));
    assert.throws(() => machine.bring([{ module: other, regions: [7, 1] }]), /another build/);
    assert.equal(machine.step(), false);
    assert.throws(() => machine.bring([{ module: other, regions: [7, 1] }, { module: own, regions: [5, 1] }]), /another build/);
    assert.equal(machine.step(), true);
});

test("files are read compressed or not, and only those of the same build", async () => {
    const index = number => new TextEncoder().encode(JSON.stringify({ mark: `0${number}`.repeat(16), packs: [] }));
    for (const way of [bytes => bytes, bytes => new Uint8Array(gzipSync(bytes))]) {
        assert.deepEqual(await readIndex(way(index(1)), mark), []);
        await assert.rejects(readIndex(way(index(2)), mark), { otherBuild: true });
        assert.ok(await readPack(way(pack(1)), mark) instanceof WebAssembly.Module);
        await assert.rejects(readPack(way(pack(2)), mark), { otherBuild: true });
    }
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

/** Packs 1 to 5 with a region each, 11 to 15. The first file calls 3, which calls 5, which calls 1. */
const packs = [[3], [], [], [5], [], [1]].map((near, at) => ({ regions: at ? [10 + at, 1] : [], near }));

/** A queue with a site whose answers `answer` gives: a number for the pack's bytes, or an error. */
async function site({ answer = name => parseInt(name), store, saves = () => false, limits } = {}) {
    const asked = [], told = [];
    let now = 0, most = 0;
    const queue = new PackQueue(packs, {
        store: store ?? await openStore(fakeCaches()), saves, tell: message => told.push(message),
        fetch: async (name, options) => {
            asked.push([parseInt(name), options]);
            most = Math.max(most, ++now);
            await pause(2);
            now--;
            const own = answer(name, asked.length);
            if (own instanceof Error) throw own;
            return Uint8Array.of(own);
        },
        compile: async bytes => {
            if (bytes[0] === 99) throw Object.assign(new Error("built again"), { otherBuild: true });
            return `module ${bytes[0]}`;
        },
    }, { wanted: 8, ahead: 2, retry: 1, longest: 4, late: 1000, ...limits });
    const got = () => asked.map(([number]) => number);
    return { queue, asked, got, told, most: () => most, came: () => told.filter(own => own.module).map(own => own.regions[0]).sort() };
}

test("wanted packs come all at once, each only once, and by the region", async () => {
    const own = await site();
    own.queue.want([12, 14, 12]);
    own.queue.want([14, 11]);
    await pause(20);
    assert.deepEqual(own.got(), [2, 4, 1]);
    assert.equal(own.most(), 3);
    assert.deepEqual(own.came(), [11, 12, 14]);
    assert.ok(own.asked.every(([, { high }]) => high));
});

test("the others come ahead, the nearest first and two at a time, and are not put in", async () => {
    const own = await site();
    own.queue.goAhead();
    await pause(50);
    assert.deepEqual(own.got(), [3, 5, 1, 2, 4]);
    assert.equal(own.most(), 2);
    assert.deepEqual(own.came(), []);
    assert.ok(own.asked.every(([, { high }]) => !high));
    own.queue.want([13]);
    await pause(20);
    assert.deepEqual(own.came(), [13]);
    assert.equal(own.asked.length, 5);
});

test("a wanted pack goes before those ahead, and one under way is not asked for twice", async () => {
    const own = await site();
    own.queue.goAhead();
    own.queue.want([14, 13]);
    await pause(1);
    assert.deepEqual(own.got(), [3, 5, 4]);
    await pause(50);
    assert.deepEqual(own.got().sort(), [1, 2, 3, 4, 5]);
    assert.deepEqual(own.came(), [13, 14]);
});

test("nothing comes ahead while the player saves data", async () => {
    const own = await site({ saves: () => true });
    own.queue.goAhead();
    own.queue.want([12]);
    await pause(20);
    assert.deepEqual(own.got(), [2]);
});

test("a second visit asks for nothing that the first one got", async () => {
    const caches = fakeCaches();
    const first = await site({ store: await openStore(caches) });
    first.queue.goAhead();
    await pause(50);
    const second = await site({ store: await openStore(caches) });
    second.queue.all();
    await pause(20);
    assert.deepEqual(second.got(), []);
    assert.deepEqual(second.came(), [11, 12, 13, 14, 15]);
    assert.deepEqual(second.told.at(-1), { whole: true });
});

test("a pack that fails comes later, past the browser's copy, and the player learns of a long wait", async () => {
    const own = await site({ answer: (_, count) => count < 4 ? new Error("offline") : 2, limits: { late: 3 } });
    own.queue.want([12]);
    await pause(60);
    assert.deepEqual(own.asked.map(([, { fresh }]) => fresh), [false, true, true, true]);
    assert.deepEqual(own.told.map(({ module, ...rest }) => module ?? rest), [{ late: true }, "module 2", { late: false }]);
});

test("failures ahead are tried again without a word", async () => {
    const own = await site({ answer: (name, count) => count < 4 ? new Error("offline") : parseInt(name) });
    own.queue.goAhead();
    await pause(80);
    assert.deepEqual([...new Set(own.got())].sort(), [1, 2, 3, 4, 5]);
    assert.deepEqual(own.told, []);
});

test("a kept pack that is damaged or of another build comes from the site again, and then ends it", async () => {
    const store = await openStore(fakeCaches());
    await store.write("2.bin", Uint8Array.of(99));
    const mended = await site({ store });
    mended.queue.want([12]);
    await pause(20);
    assert.deepEqual(mended.came(), [12]);
    assert.deepEqual(await store.read("2.bin"), Uint8Array.of(2));
    const gone = await site({ answer: () => 99 });
    gone.queue.goAhead();
    gone.queue.want([12]);
    await pause(20);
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
