import assert from "node:assert/strict";
import test from "node:test";
import { BLOCK } from "../web/disc-cache.mjs";
import { AUDIO_WORDS, CONTROL_WORDS, INPUT_BYTES, LEFT, PAUSED, pageWorkers } from "../web/shared.mjs";
import { allocateHidRing } from "../web/hid-ring.mjs";
import { hasKeptPlace, memoryStates, openAlone, openStates } from "../web/states.mjs";
import { openStorage } from "../web/storage.mjs";
import { decodeStorage } from "../web/storage-format.mjs";
import { FakeFolder, installOpfs, slotFile } from "./fake-opfs.mjs";
import { install } from "./fake-machine.mjs";

install();

const build = { id: "GAME01", scope: "demo", module: "demo", discNumber: 0, revision: 0, console: "GameCube" };
const game = { identifier: "GAME01", number: 0 };
const state = (fill, size) => slotFile(game, fill, size);

async function open() {
    const root = installOpfs();
    const dir = await root.getDirectoryHandle("demo", { create: true });
    const states = await openStates(dir, build);
    const folder = (await dir.getDirectoryHandle("states")).children.get("GAME01");
    return { root, dir, states, folder };
}

const bytesOf = async (states, name) => (await states.readState(name))?.bytes;
const names = folder => [...folder.children.keys()];

// The failures a write can meet, set on whichever file it goes to.
const faults = {
    "partial write then quota": { write: 40 },
    "trailer cut short": { write: state(2, 512).length + 5 },
    "truncate error": { truncate: true },
    "flush error": { flush: 0 },
    "trailer flush error": { flush: 1 },
};

for (const [label, fail] of Object.entries(faults)) {
    test(`a slot keeps its state after a ${label}, over several saves and a reopening`, async () => {
        const { dir, states, folder } = await open();
        let good = state(1, 512);
        await states.writeState("slot-1", good);
        for (let round = 0; round < 3; round++) {
            const [time] = await states.stateTimes(1);
            await states.writePicture(1, time, Uint8Array.of(7));
            // Both files, so that the target is among them.
            await folder.getFileHandle("slot-1.ppstate", { create: true });
            for (const name of ["slot-1.ppstate", "slot-1.b.ppstate"]) folder.children.get(name).fail = { ...fail };
            await assert.rejects(states.writeState("slot-1", state(2, 512)), { name: "QuotaExceededError" });
            for (const name of ["slot-1.ppstate", "slot-1.b.ppstate"]) folder.children.get(name).fail = {};
            const reopened = await openStates(dir, build);
            assert.deepEqual(await bytesOf(reopened, "slot-1"), good);
            assert.deepEqual(await reopened.stateTimes(1), [time]);
            assert.deepEqual(await reopened.readPicture(1, time), Uint8Array.of(7));
            good = state(3 + round, 512);
            await reopened.writeState("slot-1", good);
            assert.deepEqual(await bytesOf(states, "slot-1"), good);
        }
    });

    test(`the resume writer keeps the last state after a ${label}`, async () => {
        const { states, folder } = await open();
        await states.writeState("resume", state(1, 512));
        const writer = await states.stateWriter("resume");
        for (const name of ["resume.ppstate", "resume.b.ppstate"]) folder.children.get(name).fail = { ...fail };
        assert.throws(() => writer.write(state(2, 512)), { name: "QuotaExceededError" });
        writer.close();
        assert.deepEqual(await bytesOf(states, "resume"), state(1, 512));
    });
}

test("a failed first save of a slot leaves it empty", async () => {
    const { states, folder } = await open();
    (await folder.getFileHandle("slot-2.b.ppstate", { create: true })).fail = { write: 40 };
    await assert.rejects(states.writeState("slot-2", state(1)));
    assert.equal(await states.readState("slot-2"), undefined);
    assert.deepEqual(await states.stateTimes(2), [null, null]);
});

test("slots from before are read, replaced and removed", async () => {
    const { states, folder } = await open();
    const legacy = await (await folder.getFileHandle("slot-1.ppstate", { create: true })).createSyncAccessHandle();
    legacy.write(state(1), { at: 0 });
    legacy.close();
    assert.deepEqual(await bytesOf(states, "slot-1"), state(1));
    for (const fill of [2, 3, 4]) {
        await states.writeState("slot-1", state(fill));
        assert.deepEqual(await bytesOf(states, "slot-1"), state(fill));
    }
    await states.removeState("slot-1");
    assert.equal(await states.readState("slot-1"), undefined);
    assert.deepEqual(names(folder).filter(name => name.startsWith("slot-1")), []);
});

test("states shared by all games move to the game's folder, even after a cut-off copy", async () => {
    const root = installOpfs();
    const dir = await root.getDirectoryHandle("demo", { create: true });
    const shared = await dir.getDirectoryHandle("states", { create: true });
    const put = async (folder, name, bytes) => {
        const handle = await (await folder.getFileHandle(name, { create: true })).createSyncAccessHandle();
        handle.write(bytes, { at: 0 });
        handle.close();
    };
    await put(shared, "slot-1.ppstate", state(1));
    await put(await shared.getDirectoryHandle("GAME01", { create: true }), "slot-1.ppstate", state(1).subarray(0, 30));
    const states = await openStates(dir, build);
    assert.deepEqual(await bytesOf(states, "slot-1"), state(1));
    assert.equal(shared.children.has("slot-1.ppstate"), false);
});

test("kept places: only whole ones, old names too, the newest two", async () => {
    const { states, folder } = await open();
    const old = await (await folder.getFileHandle("kept-5.ppstate", { create: true })).createSyncAccessHandle();
    old.write(state(1), { at: 0 });
    old.close();
    assert.deepEqual(await states.readPlace(), state(1));

    folder.full = () => true;
    await assert.rejects(states.keepPlace(state(2)), { name: "QuotaExceededError" });
    folder.full = () => false;
    // A tab closed in the middle of keeping a place.
    await folder.getFileHandle("kept-9999999999999.c.ppstate", { create: true });
    assert.deepEqual(await states.readPlace(), state(1));
    assert.equal(await hasKeptPlace("demo", build), true);

    await states.keepPlace(state(2));
    await states.keepPlace(state(2));
    assert.deepEqual(await states.readPlace(), state(2));
    await states.keepPlace(state(3));
    assert.deepEqual(await states.readPlace(), state(3));
    const whole = names(folder).filter(name => name.startsWith("kept-") && folder.children.get(name).data.length);
    assert.equal(whole.length, 2);
    assert.equal(await states.keepPlace(Uint8Array.of(1, 2, 3)), false);
});

test("memory states offer the same calls", async () => {
    const states = memoryStates();
    assert.equal(await states.keepPlace(state(1)), true);
    assert.deepEqual(await states.readPlace(), state(1));
    await states.markResume(4);
    assert.equal(await states.resumeAttempted(4), true);
});

test("the storage interface carries the state calls", async () => {
    installOpfs();
    const storage = await openStorage("demo", "demo", build);
    await storage.writeState("slot-1", state(1));
    assert.deepEqual(await bytesOf(storage, "slot-1"), state(1));
    storage.close();
});

// The machine worker over the fake OPFS and guest.

Object.assign(globalThis, {
    FileReaderSync: class {},
    self: { location: { href: "https://example.invalid/titles/demo/machine-worker.mjs" } },
});
let instances = 0;
// Each worker's tick channel, closed with its page so that the test process can end.
const channels = [];
// Node's own takes up to a thousand messages in a row, and with a tick each no timer gets its turn for seconds.
globalThis.MessageChannel = class {
    port1 = { postMessage: data => this.pass("port2", data), close: () => { this.closed = true; } };
    port2 = { postMessage: data => this.pass("port1", data) };
    waiting = [];
    constructor() { channels.push(this); }
    // As in the browser, what comes before anybody listens is kept.
    pass(to, data) {
        this.waiting.push([to, data]);
        setImmediate(() => {
            if (this.closed) return;
            for (const [port, own] of this.waiting.splice(0)) {
                if (this[port].onmessage) this[port].onmessage({ data: own });
                else this.waiting.push([port, own]);
            }
        });
    }
};

// An empty module with the mark of a Play build.
const moduleBytes = Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0, 0, 14, 12, ...new TextEncoder().encode("rewiind.pair"), 7);

async function until(condition) {
    for (let i = 0; i < 1000; i++) {
        if (await condition()) return;
        await new Promise(resolve => setTimeout(resolve, 5));
    }
    assert.fail("timed out");
}

/** A page load: a fresh worker over the stored files. `close` ends it as closing the tab does. */
async function launch(root, { resume = true, earlier = false, autoResume = true, offline = false, refuse = false, manifest = build } = {}) {
    const messages = [];
    const fake = globalThis.fakeMachine = { stops: [], loaded: [], refuse, state: () => state(9) };
    const helpers = pageWorkers({ postMessage: data => globalThis.self.onmessage({ data }) });
    globalThis.postMessage = message => message.type === "page-worker" ? helpers(message) : messages.push(message);
    globalThis.fetch = async () => offline ? new Response("", { status: 503 })
        : new Response(moduleBytes, { headers: { "content-type": "application/wasm" } });
    await import(`../web/machine-worker.mjs?${++instances}`);
    const onmessage = globalThis.self.onmessage;
    const send = data => onmessage({ data });
    const control = new SharedArrayBuffer(4 * CONTROL_WORDS);
    await send({
        type: "setup", control, input: new SharedArrayBuffer(INPUT_BYTES), audio: new SharedArrayBuffer(4 * AUDIO_WORDS),
        hidIn: allocateHidRing(), hidOut: allocateHidRing(), build: manifest, resume, earlier, autoResume,
    });
    const statuses = () => messages.filter(m => m.type === "states-status").map(m => m.status);
    return {
        fake, messages, send, statuses,
        /** How often the worker has told a closing page that it can go. */
        left: () => Atomics.load(new Int32Array(control), LEFT),
        pause() { Atomics.store(new Int32Array(control), PAUSED, 1); },
        async start() {
            await send({ type: "start", files: [{ path: "demo.iso", file: new File(["test"], "demo.iso") }], options: { console: "GameCube" } });
        },
        async close() {
            for (const stop of fake.stops) stop();
            Atomics.store(new Int32Array(control), PAUSED, 0);
            await new Promise(resolve => setTimeout(resolve, 40));
            for (const channel of channels.splice(0)) channel.port1.close();
            // The browser releases a closed page's files.
            const release = folder => {
                for (const child of folder.children.values()) {
                    if (child instanceof FakeFolder) release(child);
                    else child.locked = false;
                }
            };
            release(root);
        },
    };
}

async function withResume(bytes = state(1)) {
    const opened = await open();
    await opened.states.writeState("resume", bytes);
    return opened;
}

test("an unavailable browser store allows a session backup without claiming persistence", async () => {
    const root = installOpfs();
    navigator.storage.getDirectory = async () => { throw new Error("Storage disabled"); };
    const page = await launch(root);
    try {
        assert.ok(page.messages.some(m => m.type === "notice" && m.message.includes("Export")));
        const initial = page.messages.find(m => m.type === "settings");
        assert.equal(initial.persistent, false);
        assert.equal(initial.canTransfer, true);
        page.fake.card = Uint8Array.of(4, 2);
        await page.start();
        await page.send({ type: "export" });
        const backup = page.messages.find(m => m.type === "archive").data;
        assert.deepEqual(decodeStorage("demo", backup).state.card, page.fake.card);
        page.fake.card = undefined;
        await page.send({ type: "import", data: backup });
        const restored = page.messages.filter(m => m.type === "settings").at(-1);
        assert.notEqual(initial, restored);
        assert.equal(restored.persistent, false);
        assert.equal(restored.canTransfer, true);
        assert.ok(!page.messages.some(m => m.type === "error"));
    } finally {
        await page.close();
    }
});

test("running out of space keeps the game running and export includes the pending card", async () => {
    const { root, dir } = await open();
    const page = await launch(root);
    const slot = await dir.getFileHandle("storage-b");
    slot.fail.write = 0;
    try {
        page.fake.card = Uint8Array.of(3);
        await page.start();
        page.pause();
        await until(() => page.messages.some(m => m.type === "notice" && m.message.includes("export")));
        await page.send({ type: "export" });
        const exported = page.messages.find(m => m.type === "archive");
        assert.deepEqual(decodeStorage("demo", exported.data).state.card, page.fake.card);
        assert.ok(!page.messages.some(m => m.type === "error"));
        assert.equal(page.messages.filter(m => m.type === "notice" && m.message.includes("export")).length, 1);
        slot.fail = {};
        await page.send({ type: "export" });
        assert.deepEqual(decodeStorage("demo", slot.data).state.card, page.fake.card);
        assert.ok(page.messages.some(m => m.type === "notice" && m.message.includes("has been saved")));
    } finally {
        await page.close();
    }
});

test("a failed download, then quitting and closing, leaves the resume state", async () => {
    const { root, states } = await withResume();
    for (const options of [{ offline: true }, { offline: true, resume: false }, { offline: true, earlier: true }]) {
        const page = await launch(root, options);
        await page.start();
        assert.ok(page.messages.some(m => m.type === "error" && m.message.includes("503")), "launch failed");
        await page.send({ type: "state", op: "quit" });
        await page.close();
        assert.deepEqual(await bytesOf(states, "resume"), state(1));
    }
    // Closing before Start, and with no disc.
    await (await launch(root)).close();
    const page = await launch(root);
    await page.start();
    assert.deepEqual(page.fake.loaded, [state(1)]);
    await page.close();
});

test("quitting keeps the new place, and the next launch resumes it", async () => {
    const { root, states } = await withResume();
    let page = await launch(root);
    await page.start();
    await page.send({ type: "state", op: "quit" });
    await page.close();
    assert.deepEqual(await bytesOf(states, "resume"), state(9));
    page = await launch(root);
    await page.start();
    assert.deepEqual(page.fake.loaded, [state(9)]);
    await page.close();
});

test("the place's files are waited for when the page before still has them", async () => {
    const { root, states } = await withResume();
    const before = await states.stateWriter("resume");
    setTimeout(() => { before.write(state(5)); before.close(); }, 120);
    const page = await launch(root, { resume: false });
    assert.ok(!page.messages.some(m => m.type === "notice"));
    await page.start();
    await page.send({ type: "state", op: "quit" });
    await page.close();
    assert.deepEqual(await bytesOf(states, "resume"), state(9));
});

test("quitting stores the game's last save, and no place without it", async () => {
    const { root, dir, states } = await withResume();
    const saved = async () => decodeStorage("demo", (await dir.getFileHandle("storage-b")).data)?.state.card;
    let page = await launch(root);
    await page.start();
    page.fake.card = Uint8Array.of(5);
    await page.send({ type: "state", op: "quit" });
    await page.close();
    assert.deepEqual(await saved(), Uint8Array.of(5));
    assert.deepEqual(await bytesOf(states, "resume"), state(9));

    page = await launch(root);
    await page.start();
    page.fake.card = Uint8Array.of(6);
    page.fake.state = () => state(7);
    const slots = await Promise.all(["storage-a", "storage-b"].map(name => dir.getFileHandle(name)));
    for (const slot of slots) slot.fail.write = 0;
    await page.send({ type: "state", op: "quit" });
    assert.ok(!page.messages.some(m => m.type === "error"));
    for (const slot of slots) slot.fail = {};
    for (const stop of page.fake.stops) stop();
    await page.close();
    assert.deepEqual(await bytesOf(states, "resume"), state(9));
});

test("a closing page is answered at once, also during a start and after leaving", async () => {
    const launched = async () => {
        const { root, states } = await withResume();
        const page = await launch(root, { manifest: { ...build, site: true } });
        // How often it has answered right after the question.
        const quit = () => {
            page.send({ type: "state", op: "quit" });
            return page.left();
        };
        return { page, states, quit };
    };
    const early = await launched();
    try {
        early.page.start().catch(() => { /* its files are closed */ });
        assert.equal(early.quit(), 1);
    } finally {
        await early.page.close();
    }
    assert.deepEqual(await bytesOf(early.states, "resume"), state(1));

    const late = await launched();
    try {
        await late.page.start();
        await late.page.send({ type: "home" });
        late.page.fake.state = () => state(7);
        assert.equal(late.quit(), 1);
    } finally {
        await late.page.close();
    }
    assert.deepEqual(await bytesOf(late.states, "resume"), state(9));
});

test("a state that was loaded and never followed is kept, not loaded again", async () => {
    const { root, states } = await withResume();
    let page = await launch(root);
    await page.start();
    await page.close();

    page = await launch(root);
    await page.start();
    assert.deepEqual(page.fake.loaded, []);
    assert.deepEqual(page.statuses(), ["The game started fresh. Your place is kept."]);
    assert.equal(await states.readState("resume"), undefined);
    assert.deepEqual(await states.readPlace(), state(1));
    await page.close();
});

test("with no room to keep a place, the resume state is not written over", async () => {
    const { root, states, folder } = await withResume();
    folder.full = name => name.startsWith("kept-");
    for (const options of [{ refuse: true }, {}]) {
        const page = await launch(root, options);
        await page.start();
        assert.deepEqual(page.fake.loaded, []);
        await page.send({ type: "state", op: "quit" });
        await page.close();
        assert.deepEqual(await bytesOf(states, "resume"), state(1));
    }
});

test("a refused state in an unknown format stays in place through quit", async () => {
    const unknown = Uint8Array.of(3, 7, 8);
    const { root, states } = await withResume(unknown);
    const page = await launch(root, { refuse: true });
    try {
        await page.start();
        assert.ok(page.statuses().some(status => status.includes("still saved")));
        await page.send({ type: "state", op: "quit" });
    } finally {
        await page.close();
    }
    assert.deepEqual(await bytesOf(states, "resume"), unknown);
});

for (const fault of ["read", "writer"]) {
    test(`a resume ${fault} failure leaves the file alone and warns the player`, async () => {
        const { root, states, folder } = await withResume();
        const file = await folder.getFileHandle("resume.b.ppstate");
        if (fault === "read") file.getFile = async () => { throw new Error("read failed"); };
        else file.locked = true;
        const page = await launch(root);
        try {
            await page.start();
            assert.ok(page.messages.some(m => m.type === "notice" && m.message.includes("Automatic resume")));
            assert.deepEqual(page.fake.loaded, []);
            await page.send({ type: "state", op: "quit" });
        } finally {
            await page.close();
            if (fault === "read") delete file.getFile;
        }
        assert.deepEqual(await bytesOf(states, "resume"), state(1));
    });
}

test("a refused state becomes a kept place and the game starts fresh", async () => {
    const { root, states } = await withResume();
    const page = await launch(root, { refuse: true });
    await page.start();
    await until(() => page.statuses().length);
    assert.deepEqual(page.statuses(), ["Couldn't resume, so the game started fresh. Your place is kept."]);
    assert.deepEqual(await states.readPlace(), state(1));
    assert.equal(await states.readState("resume"), undefined);
    await page.close();
});

test("a fresh launch discards the resume state once the game runs", async () => {
    const { root, states } = await withResume();
    const page = await launch(root, { resume: false });
    assert.deepEqual(await bytesOf(states, "resume"), state(1));
    await page.start();
    assert.equal(await states.readState("resume"), undefined);
    assert.deepEqual(page.fake.loaded, []);
    await page.close();
});

test("starting over from the running game discards the resume state", async () => {
    const { root, states } = await withResume();
    const page = await launch(root);
    await page.start();
    await page.send({ type: "state", op: "fresh" });
    assert.equal(await states.readState("resume"), undefined);
    await page.close();
});

test("an earlier place loads the older state and keeps the resume state beside it", async () => {
    const { root, states } = await withResume(state(2));
    await states.keepPlace(state(1));
    let page = await launch(root, { earlier: true, offline: true });
    await page.start();
    await page.close();
    assert.deepEqual(await states.readPlace(), state(1));
    assert.deepEqual(await bytesOf(states, "resume"), state(2));

    page = await launch(root, { earlier: true });
    await page.start();
    assert.deepEqual(page.fake.loaded, [state(1)]);
    assert.deepEqual(await states.readPlace(), state(2));
    assert.equal(await states.readState("resume"), undefined);
    await page.close();
});

const twoFiles = { ...build, playStart: "first", playCode: "all", site: true };

/** Stands in for the browser's workers, which a test answers itself. */
function fakeWorkers(t) {
    const made = [];
    const before = globalThis.Worker;
    globalThis.Worker = class {
        constructor() { made.push(this); }
        posted = [];
        postMessage(message) {
            if (message.port) message.port.onmessage = ({ data }) => this.posted.push(data);
            else this.posted.push(message);
        }
        terminate() { this.ended = true; }
    };
    t.after(() => { globalThis.Worker = before; });
    return made;
}

test("all code goes to the run that is there when it comes, not to a stopped one", async t => {
    const { root } = await open();
    const made = fakeWorkers(t);
    const page = await launch(root, { manifest: twoFiles });
    Object.assign(page.fake, { machines: [], completed: [] });
    let fetched = 0;
    const get = globalThis.fetch;
    globalThis.fetch = (...asked) => { fetched++; return get(...asked); };
    await page.start();
    await page.send({ type: "reset" });
    page.pause();
    assert.equal(fetched, 0);
    assert.equal(page.fake.machines.length, 2);
    assert.equal(made.length, 1);
    const code = new WebAssembly.Module(moduleBytes);
    made[0].onmessage({ data: { module: code } });
    await until(() => page.messages.some(own => own.type === "complete"));
    assert.deepEqual(page.fake.completed, [[page.fake.machines[1], code]]);
    // From now on a run starts with it. The first file is not kept, so a new start gets it from the browser's cache.
    await page.send({ type: "reset" });
    page.pause();
    await until(() => page.fake.completed.length === 2);
    assert.equal(page.fake.completed[1][0], page.fake.machines[2]);
    assert.equal(made.length, 1);
    assert.equal(fetched, 1);
    await page.close();
});

test("packs come as the game gets to them, and a new start has them all before its first step", async t => {
    const { root } = await open();
    const made = fakeWorkers(t);
    const page = await launch(root, { manifest: { ...build, playStart: "first", playPacks: "index", site: true } });
    Object.assign(page.fake, { machines: [], brought: [], wanted: [4, 7], fields: 1 });
    await page.start();
    const [{ posted }] = made;
    await until(() => posted.some(own => own.ahead));
    assert.deepEqual(posted, [
        { folder: "https://example.invalid/titles/demo/packs/", key: "index" }, { mark: "7" }, { want: [4, 7] }, { ahead: true },
    ]);
    for (const regions of [[4, 1], [7, 2]]) made[0].onmessage({ data: { module: {}, regions } });
    await until(() => page.fake.brought.length);
    await page.send({ type: "reset" });
    await until(() => page.fake.brought.length === 2);
    const [first, second] = page.fake.brought;
    assert.deepEqual(first.slice(0, 2), [page.fake.machines[0], [[4, 1], [7, 2]]]);
    assert.deepEqual(second, [page.fake.machines[1], [[4, 1], [7, 2]], 0]);
    assert.equal(made.length, 1);
    made[0].onmessage({ data: { late: true } });
    assert.match(page.messages.findLast(own => own.type === "notice").message, /on its way/);
    // After a rebuild nothing more of this one comes, and a new start gets the files of the other one.
    made[0].onmessage({ data: { failed: "built again", otherBuild: true } });
    assert.match(page.messages.findLast(own => own.type === "notice").message, /didn't load.*built again/);
    assert.ok(made[0].ended);
    await page.send({ type: "reset" });
    page.pause();
    assert.equal(made.length, 2);
    await page.close();
});

test("a run goes on when a new start cannot get the first file again", async t => {
    const { root } = await open();
    const made = fakeWorkers(t);
    const page = await launch(root, { manifest: twoFiles });
    Object.assign(page.fake, { machines: [], completed: [] });
    await page.start();
    made[0].onmessage({ data: { module: new WebAssembly.Module(moduleBytes) } });
    await until(() => page.messages.some(own => own.type === "complete"));
    const get = globalThis.fetch;
    globalThis.fetch = async () => new Response("", { status: 503 });
    const before = page.messages.findLast(own => own.type === "settings").settings;
    for (const asked of [{ type: "reset" }, { type: "settings", settings: { widescreen: true } }]) {
        page.messages.length = 0;
        await page.send(asked);
        assert.match(page.messages.find(own => own.type === "notice").message, /goes on as before.*HTTP 503/);
        assert.ok(!page.messages.some(own => own.type === "error"));
        assert.equal(page.fake.machines.length, 1);
    }
    assert.deepEqual(page.messages.findLast(own => own.type === "settings").settings, before);
    globalThis.fetch = get;
    await page.send({ type: "reset" });
    page.pause();
    assert.equal(page.fake.machines.length, 2);
    await page.close();
});

test("only a build with a profile has a worker warm its code", async t => {
    for (const warms of [false, true]) {
        const { root } = await open();
        const made = fakeWorkers(t);
        const page = await launch(root, { manifest: { ...build, playModule: "play", site: true } });
        Object.assign(page.fake, { warms, fields: 2150 });
        await page.start();
        await new Promise(resolve => setTimeout(resolve, 1100));
        page.pause();
        assert.equal(made.length, Number(warms));
        await page.close();
    }
});

test("the game goes on without the rest of its code and says so", async t => {
    const { root } = await open();
    const made = fakeWorkers(t);
    const page = await launch(root, { manifest: twoFiles });
    Object.assign(page.fake, { machines: [], completed: [] });
    await page.start();
    page.pause();
    made[0].onmessage({ data: { message: "HTTP 404" } });
    await until(() => made.length === 2 || page.messages.some(own => own.type === "error"));
    made[1].onmessage({ data: { message: "HTTP 404" } });
    await until(() => page.messages.some(own => own.type === "notice"));
    assert.match(page.messages.findLast(own => own.type === "notice").message, /didn't load.*HTTP 404/);
    assert.equal(page.fake.completed.length, 0);
    assert.ok(made.every(own => own.ended));
    await page.close();
});

test("a disc whose reader does not start ends the start with a message", async t => {
    const made = fakeWorkers(t);
    for (const works of [true, false]) {
        const { root } = await open();
        const page = await launch(root);
        const started = page.send({ type: "start", disc: { url: "https://play.test/disc", length: 4 * BLOCK }, options: { console: "GameCube" } });
        const reader = made.at(-1);
        await until(() => reader.posted.length === 2);
        assert.ok(reader.posted[0].disc && reader.posted[1].need.tell);
        if (works) reader.onmessage({ data: {} });
        else reader.onerror({});
        await started;
        page.pause();
        assert.equal(page.messages.some(own => own.type === "running"), works);
        assert.equal(page.messages.find(own => own.type === "served-disc-error")?.message, works ? undefined : "Could not start the served disc reader.");
        assert.equal(!!reader.ended, !works);
        await page.close();
    }
});

test("a page that is left closes its files, so that the next one has them at once", async () => {
    const { root, dir, states, folder } = await open();
    await states.writeState("resume", state(1));
    const page = await launch(root);
    await page.start();
    page.pause();
    const files = ["storage-a", "storage-b"].map(name => dir.children.get(name)).concat(["resume.ppstate", "resume.b.ppstate"].map(name => folder.children.get(name)));
    assert.ok(files.every(file => file.locked));
    await page.send({ type: "state", op: "quit" });
    assert.ok(files.every(file => !file.locked));
    assert.deepEqual(await bytesOf(states, "resume"), state(9));
    assert.equal(page.left(), 1);
    await page.close();
});

test("in Safari a page that closes needs no more room for its files", async () => {
    const { root, dir, states, folder } = await open();
    navigator.userAgent = "Mozilla/5.0 (iPad; CPU OS 19_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/19.0 Safari/604.1";
    const files = () => ["storage-a", "storage-b"].map(name => dir.children.get(name)).concat(["resume.ppstate", "resume.b.ppstate"].map(name => folder.children.get(name)));
    // Each time the place goes to the other file.
    for (const fill of [3, 4, 5]) {
        const page = await launch(root);
        page.fake.state = () => state(fill, 2e5);
        await page.start();
        page.pause();
        page.fake.card = new Uint8Array(1e5).fill(fill);
        for (const file of files()) file.pageBusy = true;
        await page.send({ type: "state", op: "quit" });
        for (const file of files()) file.pageBusy = false;
        await page.close();
        assert.equal((await bytesOf(states, "resume"))?.at(-1), fill);
        const storage = await openStorage("demo", "demo", build);
        assert.equal(storage.card?.at(-1), fill);
        storage.close();
    }
});

test("in Safari little space is left to the saves, and the game goes on without room for a place", async () => {
    const { root, dir, states, folder } = await open();
    await states.writeState("resume", state(1));
    navigator.userAgent = "AppleWebKit/605.1.15 (KHTML, like Gecko) Version/19.0 Safari/604.1";
    const ample = navigator.storage.estimate;
    const files = ["resume.ppstate", "resume.b.ppstate"];
    for (const [estimate, reserves] of [[async () => ({ quota: 1e9, usage: 9e8 }), false], [async () => { throw new TypeError("none"); }, false], [ample, true]]) {
        navigator.storage.estimate = estimate;
        (await states.stateWriter("resume")).close();
        assert.equal(files.some(name => folder.children.get(name).most > 1e6), reserves);
    }
    // The disk is full although the browser says otherwise.
    for (const name of ["storage-a", "storage-b"]) (await dir.getFileHandle(name, { create: true })).fail.grow = true;
    for (const name of files) folder.children.get(name).fail.grow = true;
    const page = await launch(root);
    await page.start();
    page.pause();
    assert.ok(page.messages.some(own => own.type === "running"));
    assert.ok(!page.messages.some(own => own.type === "notice"));
    await page.send({ type: "state", op: "quit" });
    await page.close();
    assert.deepEqual(await bytesOf(states, "resume"), state(1));
});

test("a file with room that was left behind is no place, and no end of the saves", async () => {
    const { root, dir, states, folder } = await open();
    const room = (file, size) => { const next = new Uint8Array(size); next.set(file.data); file.data = next; };
    // The process ended between the two steps of reserving: in the file that the writer takes when there is no place.
    room(await folder.getFileHandle("resume.b.ppstate", { create: true }), 1e5);
    await folder.getFileHandle("resume.ppstate", { create: true });
    assert.equal(await states.readState("resume"), undefined);
    for (const fill of [1, 2, 3]) {
        await states.writeState("resume", state(fill));
        const files = ["resume.ppstate", "resume.b.ppstate"].map(name => folder.children.get(name));
        const other = files.find(file => file.data.at(-30) !== fill);
        room(other, other.data.length + 1e5);
        assert.deepEqual(await bytesOf(states, "resume"), state(fill));
    }
    for (const fill of [4, 5]) {
        const storage = await openStorage("demo", "demo", build);
        assert.equal(storage.card?.at(-1), fill === 4 ? undefined : 4);
        storage.setCard(new Uint8Array(100).fill(fill));
        storage.commit();
        storage.close();
        for (const name of ["storage-a", "storage-b"]) {
            const file = dir.children.get(name);
            if (file.data.length) room(file, file.data.length + 1e5);
        }
    }
    const storage = await openStorage("demo", "demo", build);
    assert.equal(storage.card.at(-1), 5);
    storage.close();
});

test("a file that another page has open is waited for, whatever the browser calls it", async () => {
    for (const name of ["NoModificationAllowedError", "InvalidStateError"]) {
        let tries = 0;
        const handle = {};
        assert.equal(await openAlone({ createSyncAccessHandle: async () => { if (++tries < 3) throw new DOMException("held", name); return handle; } }), handle);
        assert.equal(tries, 3);
    }
    await assert.rejects(openAlone({ createSyncAccessHandle: async () => { throw new DOMException("gone", "NotFoundError"); } }), { name: "NotFoundError" });
});
