// The two files of a Play build (docs/web.md): that only files of the same build meet, and that no failure of the
// second one harms the game that runs with the first.
import assert from "node:assert/strict";
import { test } from "node:test";
import { readFileSync } from "node:fs";
import { setFlagsFromString } from "node:v8";
import { runInNewContext } from "node:vm";
import { CodeLoader, markOf, samePair } from "../web/code-loader.mjs";
import { instantiate } from "../web/machine.mjs";
import { keepBuild, removeBuild } from "../web/demo/built-games.mjs";
import { FakeFile, FakeFolder } from "./fake-opfs.mjs";

const text = word => [word.length, ...new TextEncoder().encode(word)];
const section = (id, bytes) => [id, bytes.length, ...bytes];
const list = items => [items.length, ...items.flat()];

/** A module with a mark, whose step gives `step`. With `code` it is the second file: the memory is the first one's. */
function module({ mark, step = 1, code = false, traps = false }) {
    const names = ["rewiind_init", "rewiind_step", "rewiind_complete"];
    const bodies = [[0, 0x41, 0, 0x0b], [0, 0x41, step, 0x0b], traps ? [0, 0x00, 0x0b] : [0, 0x0b]];
    return new WebAssembly.Module(Uint8Array.from([
        0, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...mark === undefined ? [] : section(0, [...text("rewiind.pair"), mark, mark]),
        ...section(1, list([[0x60, 0, 1, 0x7f], [0x60, 0, 0]])),
        ...code ? section(2, list([[...text("rewiind"), ...text("memory"), 2, 0, 1]])) : [],
        ...section(3, list([[0], [0], [1]])),
        ...code ? [] : section(5, list([[0, 1]])),
        ...section(7, list([...names.map((name, at) => [...text(name), 0, at]), ...code ? [] : [[...text("memory"), 2, 0]]])),
        ...section(10, list(bodies.map(body => [body.length, ...body]))),
    ]));
}

const first = module({ mark: 1 }), second = module({ mark: 1, step: 0, code: true });
const other = module({ mark: 2, step: 0, code: true });
const mark = markOf(first);

/** Workers that answer as `answers` say, one each. */
function workers(...answers) {
    const made = [];
    const spawn = () => {
        const worker = {
            ended: false, terminate() { this.ended = true; },
            postMessage(data) {
                this.asked = data;
                for (const answer of answers.shift() ?? []) setTimeout(() => this.ended || this.onmessage({ data: answer }));
            },
        };
        made.push(worker);
        return worker;
    };
    return { made, spawn };
}
const limits = { retry: 1, wait: 30, bytesPerMs: 1 };

test("two modules belong together only with the same mark", () => {
    assert.ok(samePair(mark, second));
    assert.ok(!samePair(mark, other));
    assert.ok(!samePair(markOf(module({})), module({ code: true })));
});

test("the code of another build never takes the place of the first file", async () => {
    const machine = await instantiate(first, {}, {});
    await assert.rejects(machine.complete(other), /another build/);
    assert.equal(machine.step(), true);
    await machine.complete(second);
    assert.equal(machine.step(), false);
});

test("nothing keeps the first file once the second has taken its place", async () => {
    setFlagsFromString("--expose-gc");
    const collect = runInNewContext("gc");
    let own = module({ mark: 1 });
    const kept = new WeakRef(own);
    const machine = await instantiate(own, {}, {});
    own = undefined;
    const settle = async () => { for (let i = 0; i < 5; i++) { await new Promise(resolve => setTimeout(resolve)); collect(); } };
    await settle();
    assert.ok(kept.deref());
    await machine.complete(second);
    await settle();
    assert.equal(kept.deref(), undefined);
    assert.equal(machine.step(), false);
});

test("a second file that fails at the hand-over leaves the first at work", async () => {
    const machine = await instantiate(first, {}, {});
    await assert.rejects(machine.complete(module({ mark: 1, step: 0, code: true, traps: true })), WebAssembly.RuntimeError);
    assert.equal(machine.step(), true);
});

test("a file of another build is asked for again, past the browser's copy, and then refused", async () => {
    const { made, spawn } = workers([{ size: 1 }, { module: other }], [{ module: second }], [{ module: other }], [{ module: other }]);
    const loader = new CodeLoader(spawn, limits);
    assert.equal(await loader.get("code", mark), second);
    assert.deepEqual(made.map(own => own.asked.fresh), [false, true]);
    loader.drop();
    await assert.rejects(loader.get("code", mark), { otherBuild: true });
    assert.equal(loader.module, undefined);
    assert.equal(made[2].asked.fresh, true);
});

test("a download that stalls ends, leaves no worker and can start again", async () => {
    const { made, spawn } = workers([], [{ size: 20 }], [{ module: second }]);
    const loader = new CodeLoader(spawn, limits);
    await assert.rejects(Promise.all([loader.get("code", mark), loader.get("code", mark)]), /stopped/);
    assert.equal(made.length, 2);
    assert.ok(made.every(own => own.ended));
    assert.equal(await loader.get("code", mark), second);
    assert.equal(await loader.get("code", mark), second);
    assert.equal(made.length, 3);
});

test("a download that nobody wants any more ends at once", async () => {
    const { made, spawn } = workers([]);
    const loader = new CodeLoader(spawn, { ...limits, wait: 60_000 });
    const asked = loader.get("code", mark);
    loader.cancel();
    await assert.rejects(asked, { cancelled: true });
    assert.equal(made.length, 1);
    assert.ok(made[0].ended);
});

const key = "a".repeat(64), builds = ["1", "2", "3"].map(own => own.repeat(64));
const bytes = (...values) => Uint8Array.from(values);
const names = folder => [...folder.children.keys()].sort();

/** The build that a page would find now, whole. */
async function playable(folder) {
    const { playStart } = JSON.parse(new TextDecoder().decode(folder.children.get(`build-${key}.json`).data));
    return [playStart, ...["start", "code"].map(which => [...folder.children.get(`build-${key}-${playStart}-${which}.wasm`).data])];
}

test("an interrupted build leaves the earlier one whole, and the next clears up", async () => {
    const put = (folder, at) => keepBuild(folder, key, { playStart: builds[at] }, bytes(at, 1), [bytes(at, 2), bytes(at, 3)]);
    // No room for the first file, the second, or the manifest.
    for (const full of ["start.wasm", "code.wasm"]) {
        const folder = new FakeFolder();
        await folder.getFileHandle(`build-${key}.wasm`, { create: true });
        await put(folder, 0);
        assert.equal(folder.children.size, 3);
        folder.full = name => name.endsWith(full);
        await assert.rejects(put(folder, 1), { name: "QuotaExceededError" });
        assert.deepEqual(await playable(folder), [builds[0], [0, 1], [0, 2, 0, 3]]);
        assert.equal(folder.children.size, 3);
    }
    const folder = new FakeFolder();
    await put(folder, 0);
    folder.children.get(`build-${key}.json`).fail = { writable: 1 };
    await assert.rejects(put(folder, 1), { name: "QuotaExceededError" });
    assert.deepEqual(await playable(folder), [builds[0], [0, 1], [0, 2, 0, 3]]);
    // The browser was closed in the middle: nobody cleared up.
    folder.children.set(`build-${key}-${builds[1]}-start.wasm`, new FakeFile("half"));
    assert.deepEqual(await playable(folder), [builds[0], [0, 1], [0, 2, 0, 3]]);
    await put(folder, 2);
    assert.deepEqual(await playable(folder), [builds[2], [2, 1], [2, 2, 2, 3]]);
    assert.equal(folder.children.size, 3);
    // The same build again, and then without a second file.
    await put(folder, 2);
    await keepBuild(folder, key, { playStart: builds[0] }, bytes(9), undefined);
    assert.deepEqual(names(folder), [`build-${key}-${builds[0]}-start.wasm`, `build-${key}.json`].sort());
    await removeBuild(folder, key);
    assert.equal(folder.children.size, 0);
});

test("the demo serves only the build that the page names", async () => {
    const root = new FakeFolder(), listeners = {};
    const folder = await root.getDirectoryHandle("rewiind-games", { create: true });
    await keepBuild(folder, key, { playStart: builds[0] }, bytes(1), [bytes(2)]);
    const scope = { addEventListener: (type, own) => listeners[type] = own };
    new Function("self", "navigator", "location", readFileSync(new URL("../web/demo/service-worker.js", import.meta.url), "utf8"))(
        scope, { storage: { getDirectory: async () => root } }, { origin: "https://example.invalid" });
    const get = async path => {
        let answer;
        listeners.fetch({ request: new Request(`https://example.invalid/titles/${key}/${path}`), respondWith: own => answer = own });
        return answer;
    };
    assert.equal((await get("build.json")).status, 200);
    for (const which of ["start", "code"]) {
        assert.equal((await get(`rewiind-game-play-${which}.wasm?v=${builds[0]}`)).status, 200);
        assert.equal((await get(`rewiind-game-play-${which}.wasm?v=${builds[1]}`)).status, 404);
    }
    assert.equal((await get("rewiind-game.wasm?v=" + builds[0])).status, 404);
});
