// The browser's save-state files (spec 06e sections 3 and 5), on a made-up file system.
//   node --test crates/cli/tests/web/states.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import { gameFolder, hasKeptPlace, memoryStates, openStates, peekState } from "../../web/states.mjs";

const wii = { id: "RSPE01", discNumber: 0 }, other = { id: "RZTE01", discNumber: 1 };

function state(build, version = 8, body = 1) {
    const header = new TextEncoder().encode(JSON.stringify({
        format: 1, game: { identifier: build.id, number: build.discNumber, revision: 0, dol_hash: "" },
    }));
    const size = new Uint8Array(4);
    new DataView(size.buffer).setUint32(0, header.length);
    return new Uint8Array(Buffer.concat([
        Buffer.from("PPSLOT\0\x01"), size, header, new Uint8Array(4), Buffer.from("PPSTATE"), Uint8Array.of(version, body),
    ]));
}

let clock = 1000;
function directory() {
    const entries = new Map();
    const missing = () => { throw new DOMException("missing", "NotFoundError"); };
    const handle = name => ({
        kind: "file", name,
        getFile: async () => Object.assign(new Blob([entries.get(name).bytes]), { lastModified: entries.get(name).time }),
        createSyncAccessHandle: async () => ({
            write: (bytes, { at }) => {
                const file = entries.get(name), all = new Uint8Array(Math.max(file.bytes.length, at + bytes.length));
                all.set(file.bytes); all.set(bytes, at);
                Object.assign(file, { bytes: all, time: ++clock });
                return bytes.length;
            },
            truncate: size => { entries.get(name).bytes = entries.get(name).bytes.slice(0, size); },
            flush() {}, close() {},
        }),
    });
    const dir = {
        kind: "directory",
        async getDirectoryHandle(name, { create } = {}) {
            if (!entries.has(name)) create ? entries.set(name, directory()) : missing();
            return entries.get(name);
        },
        async getFileHandle(name, { create } = {}) {
            if (!entries.has(name)) create ? entries.set(name, { bytes: new Uint8Array(), time: ++clock }) : missing();
            return handle(name);
        },
        async removeEntry(name) { entries.delete(name) || missing(); },
        async *entries() { for (const [name, entry] of [...entries]) yield [name, entry.kind ? entry : handle(name)]; },
        async *keys() { yield* [...entries.keys()]; },
    };
    return dir;
}
const names = async dir => (await Array.fromAsync(dir.keys())).sort();
async function put(dir, name, bytes) {
    const file = await (await dir.getFileHandle(name, { create: true })).createSyncAccessHandle();
    file.write(bytes, { at: 0 });
}

test("a state tells its game and version, and damaged ones tell nothing", async () => {
    assert.equal((await peekState(new Blob([state(wii, 7)]))).version, 7);
    for (const bytes of [new Uint8Array(), state(wii).slice(0, 30), new Uint8Array(200).fill(255)]) {
        assert.equal(await peekState(new Blob([bytes])), undefined);
    }
    assert.deepEqual([gameFolder(wii), gameFolder(other)], ["RSPE01", "RZTE01-2"]);
});

test("the newest two places stay, and old formats always do", async () => {
    for (const states of [memoryStates(), await openStates(directory(), wii)]) {
        assert.equal(await states.readPlace(), undefined);
        for (const [version, body] of [[7, 1], [8, 2], [7, 3], [8, 4], [8, 5]]) {
            assert.ok(await states.keepPlace(state(wii, version, body)));
        }
        assert.equal(await states.keepPlace(Uint8Array.of(1, 2, 3)), false);
        assert.equal((await states.readPlace()).at(-1), 5);
    }
    const dir = directory();
    const states = await openStates(dir, wii);
    for (const [version, body] of [[7, 1], [8, 2], [8, 3], [8, 4]]) await states.keepPlace(state(wii, version, body));
    const own = await (await dir.getDirectoryHandle("states")).getDirectoryHandle("RSPE01");
    const bodies = [];
    for (const name of await names(own)) {
        bodies.push(new Uint8Array(await (await (await own.getFileHandle(name)).getFile()).arrayBuffer()).at(-1));
    }
    assert.deepEqual(bodies, [1, 3, 4]);
});

test("the games of a Wii site keep their states apart, and take over what older pages left", async () => {
    const root = directory();
    Object.defineProperty(navigator, "storage", { configurable: true, value: { getDirectory: async () => root } });
    const site = await root.getDirectoryHandle("site", { create: true });
    const shared = await site.getDirectoryHandle("states", { create: true });
    await put(shared, "resume.ppstate", state(other, 8, 1));
    await put(shared, "slot-1.ppstate", state(wii, 8, 2));
    const time = (await (await shared.getFileHandle("slot-1.ppstate")).getFile()).lastModified;
    await put(shared, `slot-1-${time}.png`, Uint8Array.of(9));
    await put(shared, "kept.ppstate", state(wii, 8, 3));
    assert.equal(await hasKeptPlace("site", wii), false);

    const mine = await openStates(site, wii);
    assert.equal(await mine.readState("resume"), undefined);
    assert.equal((await mine.readState("slot-1")).bytes.at(-1), 2);
    assert.deepEqual(await mine.readPicture(1, (await mine.stateTimes(1))[0]), Uint8Array.of(9));
    assert.equal((await mine.readPlace()).at(-1), 3);
    assert.deepEqual([await hasKeptPlace("site", wii), await hasKeptPlace("site", other)], [true, false]);
    assert.deepEqual(await names(shared), ["RSPE01", "resume.ppstate"]);

    const theirs = await openStates(site, other);
    assert.equal((await theirs.readState("resume")).bytes.at(-1), 1);
    assert.deepEqual(await theirs.stateTimes(1), [null]);
    assert.equal(await theirs.readPlace(), undefined);
});
