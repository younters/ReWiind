import assert from "node:assert/strict";
import { test } from "node:test";
import { openStorage, temporaryStorage } from "../web/storage.mjs";
import { collectSite, decodeStorage, encodeFrame, restoreSite } from "../web/storage-format.mjs";
import { FakeFile, installOpfs } from "./fake-opfs.mjs";

let root;
function fresh() { root = installOpfs(); }
const open = (scope = "demo", settingsScope = scope) => openStorage(scope, settingsScope, { id: "GAME01", discNumber: 0 });
const slot = (name, scope = "demo") => root.children.get(scope).children.get(name);
const slotsBytes = (scope = "demo") => ["storage-a", "storage-b"].map(name => slot(name, scope)?.data.slice());
const writtenBytes = () => slot("storage-a").written + slot("storage-b").written;

const attributes = { owner: 1, group: 0, flags: 0, owner_access: 3, group_access: 0, other_access: 0 };
const pattern = (size, seed = 0) => Array.from({ length: size }, (_, i) => (i + seed) % 256);
const change = (storage, ...changes) => storage.change(new TextEncoder().encode(JSON.stringify(changes)));
const file = (path, contents) => ({ File: { path, attributes, contents } });
const contentsOf = storage => new Map(JSON.parse(new TextDecoder().decode(storage.wii))
    .map(record => [Object.values(record)[0].path, Object.values(record)[0].contents]));

// A version 1 slot as Preview 5 wrote it.
function oldSlot(generation, { scope = "demo", settings = {}, wii = [], kept = [], card = [] }) {
    const data = new TextEncoder().encode(JSON.stringify({ scope, settings, titleSettings: {}, wii, kept }));
    const bytes = new Uint8Array(20 + data.length + card.length);
    bytes.set(data, 20);
    bytes.set(card, 20 + data.length);
    let hash = 2166136261;
    for (const byte of bytes.subarray(20)) hash = Math.imul(hash ^ byte, 16777619);
    const view = new DataView(bytes.buffer);
    [0x50525053, 1, generation, data.length, (hash >>> 0 ^ generation ^ data.length) >>> 0]
        .forEach((word, i) => view.setUint32(i * 4, word));
    return bytes;
}

test("the runtime receives only metadata as JSON, with empty files and sparse prefixes in order", () => {
    const storage = temporaryStorage();
    const directory = { Directory: { path: "/a", attributes } };
    const sparse = { SparseFile: { path: "/a/two", attributes, prefix: [8, 9], length: 101 } };
    change(storage, directory, file("/a/one", []), sparse, file("/a/three", [0, 255]));
    const data = storage.wiiRecords;
    const view = new DataView(data.buffer);
    let at = 0;
    const part = () => {
        const end = at + 4 + view.getUint32(at);
        const bytes = data.slice(at + 4, end);
        at = end;
        return bytes;
    };
    assert.deepEqual(JSON.parse(new TextDecoder().decode(part())), [
        directory, file("/a/one", []), { SparseFile: { ...sparse.SparseFile, prefix: [] } }, file("/a/three", []),
    ]);
    assert.deepEqual([...part()], []);
    assert.deepEqual([...part()], [8, 9]);
    assert.deepEqual([...part()], [0, 255]);
    assert.equal(at, data.length);
    assert.deepEqual(contentsOf(storage).get("/a/three"), [0, 255]);
});

test("a temporary Wii session can exchange saves and per-title settings with persistent storage", async () => {
    fresh();
    const stored = await open("demo", "disc");
    stored.saveSettings({ play: true });
    change(stored, file("/a/one", [1]));
    stored.commit();
    const session = temporaryStorage("demo", "disc");
    session.import(stored.export());
    assert.deepEqual(session.settings, { play: true });
    session.saveSettings({ play: false });
    change(session, file("/a/two", [0, 255]));
    const before = session.export();
    assert.throws(() => session.import(temporaryStorage("other").export()), /different disc/);
    assert.deepEqual(session.export(), before);
    stored.import(before);
    assert.deepEqual(stored.settings, { play: false });
    assert.deepEqual([...contentsOf(stored)], [["/a/one", [1]], ["/a/two", [0, 255]]]);
    stored.close();
    assert.deepEqual((await open("demo", "another-disc")).settings, {});
});

test("more than 18 MiB commits, reopens, and a tiny later change writes little", async () => {
    fresh();
    let storage = await open();
    const contents = pattern(1024 * 1024);
    for (let n = 1; n <= 20; n++) {
        change(storage, file(`/title/00010000/${n}/data/save.bin`, contents));
        if (n % 5 === 0) storage.commit();
    }
    const before = writtenBytes();
    change(storage, file("/shared2/tiny", [1, 2, 3]));
    storage.commit();
    assert(writtenBytes() - before < 1024, `tiny change wrote ${writtenBytes() - before}`);
    storage.close();
    storage = await open();
    const found = contentsOf(storage);
    assert.equal(found.size, 21);
    assert.deepEqual(found.get("/title/00010000/20/data/save.bin"), contents);
    assert.deepEqual(found.get("/shared2/tiny"), [1, 2, 3]);
    const backup = storage.export();
    assert(backup.length < 22 * 1024 * 1024);
    storage.close();
    fresh();
    storage = await open();
    storage.import(backup);
    storage.close();
    assert.equal(contentsOf(await open()).size, 21);
});

test("changes, removals, settings, card and kept copies survive the log", async () => {
    fresh();
    let storage = await open("demo", "disc");
    change(storage, file("/a/one", [1]), { SparseFile: { path: "/a/two", attributes, prefix: [2], length: 9 } });
    storage.setCard(new Uint8Array([7]));
    storage.commit();
    change(storage, { Keep: { path: "/a/one" } }, { Keep: { path: "memory-card" } }, file("/a/one", [3]), file("/b/gone", [4]));
    change(storage, { Removed: { path: "/b" } });
    storage.setCard(new Uint8Array([8, 9]));
    storage.saveSettings({ play: true });
    const expected = storage.wii;
    storage.close();
    storage = await open("demo", "disc");
    assert.deepEqual(storage.wii, expected);
    assert.deepEqual([...storage.card], [8, 9]);
    assert.deepEqual(storage.settings, { play: true });
    const { state } = decodeStorage("demo", storage.export());
    assert.deepEqual(state.kept.map(copy => copy.path), ["/a/one", "memory-card"]);
    assert.deepEqual([...state.kept[1].contents], [7]);
    storage.close();
    const temporary = temporaryStorage();
    change(temporary, file("/a/one", [1, 2]));
    assert.deepEqual(contentsOf(temporary).get("/a/one"), [1, 2]);
});

test("an interrupted append keeps earlier records and can be retried", async () => {
    fresh();
    let storage = await open();
    change(storage, file("/a", [1]));
    storage.commit();
    change(storage, file("/a", [2]));
    storage.commit();
    const active = slot("storage-b");
    change(storage, file("/a", pattern(100)));
    active.fail.write = 30;
    assert.throws(() => storage.commit(), { name: "QuotaExceededError" });
    active.fail.write = Infinity;
    storage.close();
    storage = await open();
    assert.deepEqual(contentsOf(storage).get("/a"), [2]);
    change(storage, file("/a", [3]));
    active.fail.write = 30;
    assert.throws(() => storage.commit());
    active.fail.write = Infinity;
    storage.commit();
    storage.close();
    // A torn tail that truncation could not remove.
    const tail = new Uint8Array(active.data.length + 25);
    tail.set(active.data);
    tail.set(active.data.subarray(0, 25), active.data.length);
    active.data = tail;
    storage = await open();
    assert.deepEqual(contentsOf(storage).get("/a"), [3]);
    change(storage, file("/a", [4]));
    storage.commit();
    storage.close();
    assert.deepEqual(contentsOf(await open()).get("/a"), [4]);
});

test("a failed settings save leaves the earlier settings", async () => {
    fresh();
    let storage = await open();
    storage.saveSettings({ a: 1 });
    slot("storage-b").fail.flush = 0;
    assert.throws(() => storage.saveSettings({ a: 2 }), { name: "QuotaExceededError" });
    slot("storage-b").fail.flush = undefined;
    assert.deepEqual(storage.settings, { a: 1 });
    storage.commit();
    storage.close();
    assert.deepEqual((await open()).settings, { a: 1 });
});

test("the log is folded into the other slot, and a failed fold loses nothing", async () => {
    fresh();
    let storage = await open();
    change(storage, file("/a", [0]));
    storage.commit();
    const big = seed => file("/big", pattern(1024 * 1024, seed));
    slot("storage-a").fail.write = 100;
    for (let seed = 1; seed <= 6; seed++) {
        change(storage, big(seed));
        storage.commit();
    }
    storage.close();
    slot("storage-a").fail.write = Infinity;
    storage = await open();
    assert.deepEqual(contentsOf(storage).get("/big"), pattern(1024 * 1024, 6));
    for (let seed = 7; seed <= 14; seed++) {
        change(storage, big(seed));
        storage.commit();
    }
    storage.close();
    assert(slot("storage-a").data.length + slot("storage-b").data.length < 16 * 1024 * 1024);
    assert.deepEqual(contentsOf(await open()).get("/big"), pattern(1024 * 1024, 14));
});

test("version 1 storage and backups stay readable, and are not written over", async () => {
    fresh();
    const older = oldSlot(3, { card: [1] });
    const newer = oldSlot(4, {
        settings: { a: 1 }, wii: [file("/a", [5, 6])], card: [2],
        kept: [{ path: "memory-card", time: 1, contents: [1] }, { path: "/a", time: 2, contents: file("/a", [4]) }],
    });
    const dir = await root.getDirectoryHandle("demo", { create: true });
    (await dir.getFileHandle("storage-a", { create: true })).data = newer;
    (await dir.getFileHandle("storage-b", { create: true })).data = older;
    let storage = await open();
    assert.deepEqual([...storage.card], [2]);
    assert.deepEqual(storage.settings, { a: 1 });
    assert.deepEqual(contentsOf(storage).get("/a"), [5, 6]);
    storage.setCard(new Uint8Array([3]));
    storage.commit();
    assert.deepEqual(slot("storage-a").data, newer);
    storage.import(newer);
    assert.deepEqual([...storage.card], [2]);
    assert.throws(() => storage.import(oldSlot(9, { scope: "other" })), /different disc/);
    assert.throws(() => storage.import(newer.subarray(0, newer.length - 1)));
    assert.deepEqual([...storage.card], [2]);
});

test("a failed import leaves what was there", async () => {
    fresh();
    let storage = await open();
    storage.setCard(new Uint8Array([1]));
    storage.commit();
    const backup = storage.export();
    storage.setCard(new Uint8Array([2]));
    storage.commit();
    slot("storage-a").fail.write = 10;
    assert.throws(() => storage.import(backup));
    assert.deepEqual([...storage.card], [2]);
    slot("storage-a").fail.write = Infinity;
    storage.close();
    assert.equal((await open()).card[0], 2);
});

async function twoTitles() {
    fresh();
    const marker = async (value, scope) => {
        const storage = await open(scope);
        storage.setCard(new Uint8Array([value]));
        storage.commit();
        storage.close();
    };
    await marker(1, "demo");
    await marker(1, "other");
    const scopes = JSON.parse(JSON.stringify(await collectSite(root)));
    for (const value of [2, 3, 4]) {
        await marker(value, "demo");
        await marker(value, "other");
    }
    return scopes;
}
const card = async scope => {
    const storage = await open(scope);
    storage.close();
    return storage.card[0];
};

test("a site export restores, including version 1 records into a new browser", async () => {
    const scopes = await twoTitles();
    assert.equal(await restoreSite(root, scopes), 2);
    assert.equal(await card("demo"), 1);
    assert.equal(await card("other"), 1);
    fresh();
    await restoreSite(root, { demo: { "storage-a": Buffer.from(oldSlot(8, { card: [6] })).toString("base64") } });
    assert.equal(await card("demo"), 6);
});

test("an invalid site import writes nothing", async () => {
    const scopes = await twoTitles();
    const before = [...slotsBytes("demo"), ...slotsBytes("other")];
    for (const bad of [
        { ...scopes, other: { "storage-a": "AAAA" } },
        { ...scopes, other: { "storage-a": "not base64!" } },
        { ...scopes, "..": scopes.demo },
        { demo: scopes.other && { "storage-b": Buffer.from(oldSlot(9, { scope: "x" })).toString("base64") } },
        null,
    ]) {
        await assert.rejects(restoreSite(root, bad));
        assert.deepEqual([...slotsBytes("demo"), ...slotsBytes("other")], before);
    }
});

test("site backups report unreadable storage rather than omitting a title", async () => {
    await twoTitles();
    slot("storage-b", "other").getFile = async () => { throw new Error("read failed"); };
    await assert.rejects(collectSite(root), /read failed/);
    await twoTitles();
    slot("storage-b", "other").data = Uint8Array.of(1, 2, 3);
    await assert.rejects(collectSite(root), /Could not read/);
});

test("a failure on close rolls back the first title even when there is no room to rewrite its old slot", async () => {
    const scopes = await twoTitles();
    const first = slot("storage-a", "demo"), second = slot("storage-a", "other");
    second.createWritable = async () => {
        first.fail.writable = 1;
        second.fail.close = true;
        return FakeFile.prototype.createWritable.call(second);
    };
    await assert.rejects(restoreSite(root, scopes), /close failed/);
    assert.equal(await card("demo"), 4);
    assert.equal(await card("other"), 4);
});

test("an OPFS short read is retried and a stalled read does not reopen a stale slot", async () => {
    await twoTitles();
    const latest = slot("storage-b", "demo");
    let limit = 4;
    latest.createSyncAccessHandle = async () => {
        const handle = await FakeFile.prototype.createSyncAccessHandle.call(latest);
        const read = handle.read;
        handle.read = (buffer, options) => read(buffer.subarray(0, limit), options);
        return handle;
    };
    assert.equal(await card("demo"), 4);
    slot("storage-a", "demo").data = oldSlot(1, { card: [1] });
    limit = 0;
    await assert.rejects(open(), /complete storage record/);
});

test("a failed write during a site import keeps every title's current record", async () => {
    for (const scope of ["demo", "other"]) {
        for (const name of ["storage-a", "storage-b"]) {
            const scopes = await twoTitles();
            slot(name, scope).fail.writable = 1;
            const failed = await restoreSite(root, scopes).then(() => false, () => true);
            const expected = failed ? 4 : 1;
            assert.equal(await card("demo"), expected);
            assert.equal(await card("other"), expected);
        }
    }
});

test("a record whose files share their bytes is refused", () => {
    const share = { "\u0000bytes": [0, 4] };
    const record = files => encodeFrame(1, {
        scope: "demo", settings: {}, titleSettings: {}, kept: [], card: new Uint8Array(4),
        wii: files.map((contents, i) => ({ File: { path: `/${i}`, attributes, contents } })),
    });
    assert.equal(decodeStorage("demo", record([new Uint8Array(4)])).state.wii.size, 1);
    assert.throws(() => decodeStorage("demo", record([share, share])), /Invalid storage record/);
});

test("a reload waits until the page before it has let go of its saves", async () => {
    fresh();
    const before = await open();
    let after;
    const opened = open().then(storage => after = storage);
    await new Promise(resolve => setTimeout(resolve, 120));
    assert.equal(after, undefined);
    change(before, file("/late", [7]));
    before.commit();
    before.close();
    await opened;
    assert.deepEqual(contentsOf(after).get("/late"), [7]);
    after.close();
});

test("saves that another tab keeps open are refused after some seconds", async t => {
    fresh();
    const other = await open();
    t.mock.timers.enable({ apis: ["setTimeout"] });
    let refused;
    const opened = open().catch(error => refused = error);
    let waited = 0;
    for (; !refused && waited < 20_000; waited += 50) {
        await new Promise(resolve => setImmediate(resolve));
        t.mock.timers.tick(50);
    }
    await opened;
    assert.equal(refused.name, "NoModificationAllowedError");
    assert.ok(waited > 4_000 && waited < 7_000, `gave up after ${waited} ms`);
    other.close();
    (await open()).close();
});
