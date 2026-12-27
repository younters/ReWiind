// Synthetic reports from spec 06c. Exercise the same mappings and shared entry writer as the page.
import assert from "node:assert/strict";
import { setTimeout as delay } from "node:timers/promises";
import {
    DsuPointer, assignTargets, calibrateMotion, conflictingSlots, decodePad, frameReader, fresh,
    mapAcceleration, mapGameCube, mapRemote, preferences, remoteExtension, stickAxis, stickByte, touchBounds,
} from "../../web/dsu-host.mjs";
import { ButtonGate, mapping, phoneExtension, pressedControls } from "../../web/page.mjs";
import { phoneHost } from "../../web/phone-host.mjs";
import { GAMECUBE_BUTTONS as GC, MOTION, NUNCHUK, POINTER, REMOTE, encodeState, neutralState } from "../../web/phone-link.mjs";
import { CONTROL_WORDS, INPUT_BYTES, INPUT_ENTRY_BYTES as ENTRY } from "../../web/shared.mjs";

function body({
    slot = 0, buttons1 = 0, buttons2 = 0, home = false, analog = [],
    sticks = [128, 128, 128, 128], accel = [0, 1, 0], gyro = [0, 0, 0], touches = [],
} = {}) {
    const bytes = new Uint8Array(80);
    const view = new DataView(bytes.buffer);
    bytes.set([slot, 2, 2, 1]);
    bytes[11] = 1;
    bytes.set([buttons1, buttons2, Number(home)], 16);
    bytes.set(sticks, 20);
    bytes.set(analog, 24);
    touches.forEach(({ id, point }, i) => {
        const offset = 36 + i * 6;
        bytes.set([1, id], offset);
        point.forEach((value, j) => view.setUint16(offset + 2 + 2 * j, value, true));
    });
    accel.forEach((value, i) => view.setFloat32(56 + 4 * i, value, true));
    gyro.forEach((value, i) => view.setFloat32(68 + 4 * i, value, true));
    return bytes;
}

const report = options => decodePad(body(options));
const near = (actual, expected) => {
    assert.equal(actual?.length, expected.length);
    actual.forEach((value, i) => assert.ok(Math.abs(value - expected[i]) < 1e-6, `${actual} ≠ ${expected}`));
};

const prefs = preferences();
assert.deepEqual(prefs.slots, [0, 1, 2, 3].map(player => ({
    enabled: true, target: "remote", player, extension: "page", motion: true, sign: 1, turned: false,
    pointer: "off", sensitivity: 1, invertX: false, invertY: false, touchBounds: null,
})));
const legacy = preferences({ address: " localhost ", sign: -1, turned: true });
assert.equal(legacy.address, "localhost");
assert.ok(legacy.slots.every(row => row.sign === -1 && row.turned));
assert.deepEqual(preferences(JSON.parse(JSON.stringify(legacy))), legacy);
const config = prefs.slots[0];
const conflict = [config, { ...config, player: 0 }, { ...config, target: "gamecube" }, { ...config, enabled: false }];
assert.deepEqual([...conflictingSlots(conflict)], [0, 1]);

// Multiple complete frames and a partial trailing frame in one chunk, plus byte-sized reads.
const wire = new Uint8Array(4 * 81);
wire[81] = 1;
wire.set(body({ slot: 3, buttons1: 0x81, buttons2: 0x22 }), 82);
wire.set([2, 3], 162);
for (const chunks of [Array(wire.length).fill(1), [80, 165, 79], [1, 13, 200, 4, 106], [324]]) {
    const result = [];
    const controller = new Map();
    const feed = frameReader((kind, bytes) => {
        if (kind === 1) {
            const pad = decodePad(bytes);
            controller.set(pad.slot, pad);
        }
        if (kind === 2) controller.delete(bytes[0]);
        result.push([kind, [...controller.keys()]]);
    });
    let offset = 0;
    for (const length of chunks) {
        feed(wire.subarray(offset, offset + length));
        offset += length;
    }
    assert.equal(offset, wire.length);
    assert.deepEqual(result, [[0, []], [1, [3]], [2, []], [0, []]]);
}
assert.equal(decodePad(body({ gyro: [NaN, 1, 2] })), undefined);

const bits1 = ["left", "down", "right", "up", "options", "r3", "l3", "share"];
const bits2 = ["y", "b", "a", "x", "r1", "l1", "r2", "l2"];
for (const [field, names] of [["buttons1", bits1], ["buttons2", bits2]]) {
    names.forEach((name, i) => {
        const decoded = report({ [field]: 0x80 >> i });
        assert.deepEqual(Object.keys(decoded.buttons).filter(key => decoded.buttons[key]), [name]);
    });
}
for (const [field, entries] of [
    ["buttons1", [GC.left, GC.down, GC.right, GC.up, GC.start, 0, 0, 0]],
    ["buttons2", [GC.y, GC.b, GC.a, GC.x, GC.z, 0, GC.r, GC.l]],
]) {
    entries.forEach((value, i) => assert.equal(mapGameCube(report({ [field]: 0x80 >> i })).buttons, value));
}
for (const [field, plain, classic] of [
    ["buttons1", [REMOTE.left, REMOTE.down, REMOTE.right, REMOTE.up, REMOTE.plus, 0, 0, REMOTE.minus],
        [1 << 5, 1 << 7, 1 << 6, 1 << 8, 1 << 4, 0, 0, 1 << 13]],
    ["buttons2", [REMOTE.one, REMOTE.b, REMOTE.a, REMOTE.two, 0, 0, 0, 0],
        [1 << 3, 1 << 1, 1, 1 << 2, 1 << 9, 1 << 12, 1 << 10, 1 << 11]],
]) {
    plain.forEach((value, i) => {
        const decoded = report({ [field]: 0x80 >> i, home: true });
        assert.equal(mapRemote(decoded, "none", config).buttons, value | REMOTE.home);
        const classicReport = mapRemote(decoded, "classic", config);
        assert.equal(classicReport.buttons, REMOTE.home);
        assert.equal(classicReport.classicButtons, classic[i]);
    });
}

const controls = report({ buttons1: 0xf9, buttons2: 0xff, home: true,
    sticks: [0, 255, 128, 64], analog: [2, 3, 4, 5, 6, 33, 177, 8, 9, 10, 210, 91] });
const gc = mapGameCube(controls);
assert.deepEqual(gc, { buttons: 0xfff, sticks: [-1, 1, 0, -0.5], triggers: [91, 210], analog: [177, 33] });
for (const raw of [0, 1, 64, 127, 128, 129, 192, 254, 255]) assert.equal(stickByte(stickAxis(raw)), raw);
const plain = mapRemote(controls, "none", config);
assert.equal(plain.buttons, Object.values(REMOTE).reduce((mask, bit) => mask | bit, 0));
assert.equal(mapRemote(report({ buttons2: 4 }), "nunchuk", config).nunchukButtons, 2);
assert.equal(mapRemote(report({ buttons2: 1 }), "nunchuk", config).nunchukButtons, 1);
const nunchuk = mapRemote(controls, "nunchuk", config);
assert.deepEqual(nunchuk.sticks, [-1, 1]);
assert.equal(nunchuk.nunchukButtons, 3);
assert.deepEqual(nunchuk.acceleration, [0, 0, 1]);
const classic = mapRemote(controls, "classic", config);
assert.equal(classic.buttons, REMOTE.home);
assert.equal(classic.classicButtons, 0x3fff);
assert.deepEqual(classic.sticks, gc.sticks);
assert.deepEqual(classic.triggers, gc.triggers);
const travelOnly = mapGameCube(report({ analog: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 250, 100] }));
assert.deepEqual(travelOnly.triggers, [100, 250]);
assert.equal(travelOnly.buttons & (GC.l | GC.r), 0);
assert.deepEqual(mapGameCube(report({ buttons2: 3 })).triggers, [0, 0]);

assert.equal(calibrateMotion({ report: report({ accel: [0.1, -1, 0.1] }), time: 10 }, 20), -1);
assert.equal(calibrateMotion({ report: report(), time: 20 }, 20), 1);
assert.throws(() => calibrateMotion({ report: report(), time: 20 }, 520), /fresh/);
assert.throws(() => calibrateMotion({ report: report({ accel: [1, 0, 0] }), time: 10 }, 20), /flat/);
assert.throws(() => calibrateMotion({ report: report({ accel: [0, 2, 0] }), time: 10 }, 20), /steady/);
assert.throws(() => calibrateMotion({ report: report({ gyro: [0, 0, 25] }), time: 10 }, 20), /steady/);
near(mapAcceleration([0.4, -1, -0.25], { sign: -1, turned: true }), [-0.25, 0.4, 1]);
assert.deepEqual(mapAcceleration([-5, 4, 8], config), [3, -3, 3]);
assert.equal(mapRemote(controls, "none", { ...config, motion: false }).acceleration, undefined);

const gyro = { ...config, pointer: "gyro" };
const gyroPad = report({ gyro: [26, 34, 999] });
const aim = new DsuPointer();
aim.update(gyroPad, 1, gyro);
near(aim.point(gyroPad, gyro), [0.5, 0.5]);
aim.update(gyroPad, 51, gyro);
near(aim.point(gyroPad, gyro), [0.45, 0.45]);
near(aim.point(gyroPad, { ...gyro, invertX: true, sensitivity: 2 }), [0.6, 0.4]);
aim.update(gyroPad, 152, gyro);
near(aim.point(gyroPad, gyro), [0.45, 0.45]);
aim.update(gyroPad, 152, gyro);
near(aim.point(gyroPad, gyro), [0.45, 0.45]);
aim.recenter();
near(aim.point(gyroPad, gyro), [0.5, 0.5]);
aim.update(gyroPad, 220, gyro);
aim.update(report({ gyro: [0, 0, 1000] }), 260, gyro);
near(aim.point(gyroPad, gyro), [0.5, 0.5]);
aim.update(gyroPad, 320, gyro);
aim.clear(); // the same reset called on pause, disconnect and source change
aim.update(gyroPad, 325, gyro);
near(aim.point(gyroPad, gyro), [0.5, 0.5]);
for (let i = 1; i <= 6; i++) aim.update(gyroPad, 325 + 100 * i, gyro);
assert.equal(aim.point(gyroPad, gyro), undefined);

assert.throws(() => touchBounds([10, 100], [10, 200]), /opposite corners/);
assert.throws(() => touchBounds([10, 100], [20, 100]), /opposite corners/);
const touch = { ...config, pointer: "touch", touchBounds: touchBounds([4660, 6432], [100, 200]) };
assert.deepEqual(touch.touchBounds, [100, 200, 4660, 6432]);
const inTouch = { id: 11, point: [1240, 3316] };
const otherTouch = { id: 12, point: [4660, 6432] };
const firstTouch = report({ touches: [inTouch, otherTouch] });
const swapped = report({ touches: [otherTouch, inTouch] });
assert.deepEqual(firstTouch.touches, [inTouch, otherTouch]);
aim.clear();
aim.update(firstTouch, 1, touch);
near(aim.point(firstTouch, touch), [0.25, 0.5]);
aim.update(swapped, 2, touch);
near(aim.point(swapped, { ...touch, sensitivity: 2, invertX: true }), [1, 0.5]);
assert.equal(aim.point(swapped, { ...touch, touchBounds: null }), undefined);
const released = report({ touches: [otherTouch] });
aim.update(released, 3, touch);
assert.equal(aim.point(released, touch), undefined);
aim.update(released, 4, touch);
near(aim.point(released, touch), [1, 1]);
assert.equal(aim.point(released, { ...touch, sensitivity: 2 }), undefined);
const outside = report({ touches: [{ ...otherTouch, point: [5000, 6432] }] });
aim.update(outside, 5, touch);
assert.equal(aim.point(outside, { ...touch, sensitivity: 0.5 }), undefined);

const input = new Uint8Array(new SharedArrayBuffer(INPUT_BYTES));
const scratch = new Uint8Array(INPUT_BYTES);
const control = new Int32Array(new SharedArrayBuffer(CONTROL_WORDS * 4));
const view = new DataView(input.buffer);
const pad = {
    mapping: "standard", axes: [0.5, 0.25, 0, 0],
    buttons: Array.from({ length: 17 }, (_, i) => ({ value: Number(i === 1) })),
};
const phone = { ...neutralState(), flags: NUNCHUK | MOTION | POINTER, remote: REMOTE.minus,
    nunchukButtons: 1, pointer: [0.25, 0.75], acceleration: [1, 0, 0] };
let calibrating = false;
const gate = new ButtonGate(() => calibrating);
const localMotion = [0, 0, 1];
const keyboard = mapping({});
assert.equal(keyboard.motionKeys.recenter_dsu_pointer, "F8");
assert.equal(mapping({ keyboard: { recenter_dsu_pointer: "u" } }).motionKeys.recenter_dsu_pointer, "KeyU");
assert.equal(mapping({ keyboard: { recenter_dsu_pointer: "f10" } }).motionKeys.recenter_dsu_pointer, "F10");
const remotes = [0, 1, 2, 3].map(() => ({ update: () => ({ remote: localMotion, nunchuk: localMotion }) }));
const empty = { gamecube: [], remote: [] };
function write({ dsu = empty, extensions = ["nunchuk"], phones = [], keys = [], time = 0, pads = [pad] } = {}) {
    pressedControls(pads, {}, new Set(keys), [0.75, 0.25], 0, keyboard, input, scratch, control, gate,
        { now: time, extensions, phones, remotes, dsu });
}
const accel = () => [0, 4, 8].map(i => view.getFloat32(4 * ENTRY + 25 + i, true));
const pointer = () => input[4 * ENTRY + 3] ? [5, 9].map(i => view.getFloat32(4 * ENTRY + i, true)) : undefined;
const remoteButtons = () => view.getUint16(4 * ENTRY + 1, true);

write();
assert.equal(view.getUint16(1, true), GC.b);
assert.equal(remoteButtons(), REMOTE.b);
assert.deepEqual(pointer(), [0.75, 0.25]);
write({ phones: [phone] });
assert.equal(phoneExtension(phone), "nunchuk");
assert.equal(remoteButtons(), REMOTE.b | REMOTE.minus);
assert.deepEqual(pointer(), phone.pointer);
assert.deepEqual(accel(), phone.acceleration);
assert.equal(input[4 * ENTRY + 15], 1);

const sample = { report: report({ buttons2: 0x25, sticks: [0, 128, 255, 128], accel: [0.5, 1, 0.25] }), time: 100 };
assert.ok(fresh(sample, 599));
assert.equal(fresh(sample, 600), false);
assert.equal(assignTargets(conflict, [sample, sample, sample, sample], 110).remote[0], undefined);
const forGc = assignTargets([{ ...config, target: "gamecube" }], [sample], 110);
write({ dsu: forGc, keys: ["KeyZ", "KeyW", "KeyD"] });
assert.equal(view.getUint16(1, true), GC.a | GC.l);
assert.equal(input[3], 255);
assert.equal(input[5], 255);
assert.equal(input[7], 255);
assert.equal(input[9], 255);
assert.equal(remoteButtons(), REMOTE.a | REMOTE.b | REMOTE.minus);

const forRemote = assignTargets([config], [sample], 110);
write({ dsu: forRemote, phones: [phone], keys: ["KeyX", "KeyA"] });
assert.equal(view.getUint16(1, true), GC.b);
assert.equal(remoteButtons(), REMOTE.a | REMOTE.b | REMOTE.minus);
assert.deepEqual(accel(), [0.25, 0.5, 1]);
assert.deepEqual(pointer(), phone.pointer);
assert.equal(input[4 * ENTRY + 13], 1);
assert.equal(input[4 * ENTRY + 15], 3);
assert.equal(view.getFloat32(4 * ENTRY + 49, true), 1);

const classicConfig = { ...config, extension: "classic", pointer: "gyro" };
const forClassic = assignTargets([classicConfig], [sample], 110);
const chosen = remoteExtension(phoneExtension(phone), classicConfig, "7:0", forClassic.remote[0]);
assert.deepEqual(chosen, { kind: "classic", selection: "7:0" });
assert.equal(remoteExtension("nunchuk", classicConfig, "7:0", undefined, chosen).kind, "classic");
assert.equal(remoteExtension("nunchuk", classicConfig, "7:0", undefined, chosen, true).kind, "nunchuk");
assert.equal(remoteExtension("nunchuk", classicConfig, "8:0", undefined, chosen).kind, "nunchuk");
for (const [kind, byte] of [["none", 1], ["nunchuk", 2], ["classic", 3]]) {
    const explicit = remoteExtension(phoneExtension(phone), { extension: kind }, "7:0", true).kind;
    write({ dsu: forClassic, extensions: [explicit], phones: [phone] });
    assert.equal(input[4 * ENTRY + 37], byte);
}
assert.equal(input[4 * ENTRY + 20], 1); // A goes to Classic
assert.equal(input[4 * ENTRY + 21], 0x18); // L click and ZL
assert.equal(remoteButtons(), REMOTE.minus);
assert.equal(pointer(), undefined); // DSU owns it even when off-picture
forClassic.remote[0].point = [0.5, 0.25];
write({ dsu: forClassic, extensions: [chosen.kind], phones: [phone] });
assert.deepEqual(pointer(), [0.5, 0.25]);

const motionOff = assignTargets([{ ...config, motion: false }], [sample], 110);
write({ dsu: motionOff, phones: [phone] });
assert.deepEqual(accel(), phone.acceleration);
assert.equal(remoteButtons(), REMOTE.a | REMOTE.minus);
write({ dsu: motionOff });
assert.deepEqual(accel(), localMotion);
write({ dsu: assignTargets([config], [sample], 600), phones: [phone] });
assert.equal(remoteButtons(), REMOTE.b | REMOTE.minus);
assert.deepEqual(accel(), phone.acceleration);

calibrating = true;
write({ dsu: forRemote, phones: [phone], keys: ["KeyC"] });
assert.equal(remoteButtons(), 0);
assert.equal(input[4 * ENTRY + 15], 0);
calibrating = false;
write({ dsu: forRemote, phones: [phone], keys: ["KeyC"] });
assert.equal(remoteButtons(), 0);
write();
write({ dsu: forRemote, phones: [phone], keys: ["KeyC"] });
assert.equal(remoteButtons(), REMOTE.a | REMOTE.minus | REMOTE.one);

const assigned = assignTargets([{ ...config, player: 2 }], [sample], 110);
write({ dsu: assigned, pads: [undefined, pad] });
assert.equal(remoteButtons(), 0);
assert.equal(view.getUint16(5 * ENTRY + 1, true), REMOTE.b);
assert.equal(view.getUint16(6 * ENTRY + 1, true), REMOTE.a);
assert.equal(input[2 * ENTRY], 0);
assert.equal(input[6 * ENTRY], 1);

console.log("DSU framing, preferences, mappings, pointer and browser input priority passed");

// Exercise discovery and reconnect with the real panel and fetch reader, using in-memory
// DOM nodes and HTTP responses. The Rust integration test exercises the network listener.
class Element {
    children = [];
    dataset = {};
    constructor(tag) { this.tag = tag; }
    append(...children) {
        for (const child of children) if (child instanceof Element) child.parent = this;
        this.children.push(...children);
    }
    remove() { this.parent.children = this.parent.children.filter(child => child !== this); }
    replaceChildren(...children) { this.children = children; }
    setAttribute(name, value) { this[name] = value; }
    querySelector(selector) {
        for (const child of this.children) {
            if (!(child instanceof Element)) continue;
            if (selector.startsWith(".") && child.className === selector.slice(1)) return child;
            const found = child.querySelector(selector);
            if (found) return found;
        }
    }
}

// No direct connection: the phone's input arrives through the relay.
globalThis.RTCPeerConnection = class {
    createDataChannel() { return { close() {}, send() {} }; }
    async createOffer() { throw new Error("No WebRTC here"); }
    async addIceCandidate() {}
    close() {}
};

const fakeDocument = () => {
    globalThis.document = { createElement: tag => new Element(tag), body: new Element("body") };
    const storage = () => {
        const items = new Map();
        return { getItem: key => items.get(key), setItem: (key, value) => items.set(key, value) };
    };
    globalThis.localStorage = storage();
    globalThis.sessionStorage = storage();
};
const until = async (condition, message) => {
    const end = performance.now() + 3000;
    while (!condition() && performance.now() < end) await delay(5);
    assert.ok(condition(), message);
};

fakeDocument();
globalThis.fetch = async () => new Response("<html>Static host</html>");
const offline = phoneHost();
await offline.start();
assert.equal(document.body.children[0].hidden, true);
offline.close();

for (const qr of [false, true]) {
    fakeDocument();
    localStorage.setItem("alchemii-dsu", JSON.stringify({ address: "localhost", sign: -1, turned: true }));
    const availableSlots = [0, 1, 2, 3].map(slot => ({ slot, enabled: true, state: "receiving" }));
    let selected = { address: "localhost", selection_id: 3, slots: availableSlots, receiving: true };
    let stream, opens = 0, posts = 0, receivedPhone = false;
    globalThis.fetch = async (route, { signal, headers } = {}) => {
        switch (route) {
            case "/__alchemii/phone/room":
                return qr ? Response.json({ room: "room", host: "host", peers: ["phone"], qr: "<svg/>", url: "https://example.test/" })
                    : new Response(null, { status: 404 });
            case "/__alchemii/phone/recv":
                if (!receivedPhone) {
                    receivedPhone = true;
                    const state = Buffer.from(encodeState({ ...phone, remote: REMOTE.home }, 1)).toString("base64");
                    return Response.json([
                        { from: "phone", data: { t: "slot", slot: 3 } },
                        { from: "phone", data: { t: "s", b: state } },
                    ]);
                }
                return new Promise(() => {});
            case "/__alchemii/dsu/status":
                assert.equal(headers["Alchemii-Phone"], "1");
                return Response.json(selected);
            case "/__alchemii/dsu/connect":
                posts++;
                return Response.json(selected);
            case "/__alchemii/dsu/stream": {
                opens++;
                const response = new ReadableStream({
                    start(controller) {
                        stream = controller;
                        signal.addEventListener("abort", () => controller.error(new Error("Aborted")), { once: true });
                    },
                });
                return new Response(response, { headers: { "Alchemii-DSU-Selection": selected.selection_id } });
            }
            default: throw new Error(`Unexpected request for ${route}`);
        }
    };

    const host = phoneHost();
    try {
        host.dsu.setSession(false, false);
        await host.start();
        await until(() => host.dsu.available, "DSU settings should be available with input suspended");
        assert.equal(opens, 0);
        assert.equal(posts, 0);
        host.dsu.setSession(true, true);
        await until(() => opens === 1, "saved selection should start the stream");
        assert.equal(host.available, qr);
        assert.ok(host.dsu.available);
        const aside = document.body.children[0];
        assert.equal(aside.hidden, false);
        assert.equal(aside.dataset.dsuOnly === "true", !qr);
        assert.ok(aside.querySelector(".dsu"));
        assert.equal(posts, 0);
        const migrated = JSON.parse(localStorage.getItem("alchemii-dsu"));
        assert.ok(migrated.slots.every(slot => slot.sign === -1 && slot.turned));
        assert.equal(migrated.sign, undefined);

        const latest = () => host.dsu.targets(performance.now()).remote[3];
        const remote4 = 7 * ENTRY;
        const layout = Array(4).fill("nunchuk");
        if (qr) {
            await until(() => host.slots()[3]?.remote === REMOTE.home, "QR phone should supply input on player 4");
            write({ phones: host.slots(), extensions: layout });
            assert.equal(view.getUint16(remote4 + 1, true), REMOTE.home);
        }
        stream.enqueue(wire.subarray(81, 98));
        stream.enqueue(wire.subarray(98, 162));
        await until(latest, "split pad report should appear");
        assert.equal(latest().config.sign, -1);
        if (qr) {
            write({ phones: host.slots(), dsu: host.dsu.targets(performance.now()), extensions: layout });
            assert.equal(view.getUint16(remote4 + 1, true), REMOTE.home | REMOTE.left | REMOTE.minus | REMOTE.a);
            assert.equal(view.getFloat32(remote4 + 5, true), phone.pointer[0]);
            assert.equal(view.getFloat32(remote4 + 33, true), -1);
        }
        stream.enqueue(wire.subarray(162, 243));
        await until(() => !latest(), "clear frame should release the pad");

        if (!qr) {
            stream.enqueue(wire.subarray(81, 162));
            await until(latest, "live pad should return");
            stream.error(new Error("Transport lost"));
            await until(() => !latest(), "stream error should release the pad");
            await until(() => opens === 2, "unchanged selection should reconnect");
            stream.enqueue(wire.subarray(81, 162));
            await until(latest, "reconnected pad should return");
            selected = { ...selected, address: null, selection_id: 4 };
            await until(() => host.dsu.targets(performance.now()).assigned.length === 4
                && !host.dsu.targets(performance.now()).assigned[3], "remote selection change should clear assignment");
            assert.equal(opens, 2);
            assert.equal(posts, 0);
            assert.equal(latest(), undefined);
        } else {
            host.dsu.setSession(false, false);
            assert.equal(latest(), undefined);
            await delay(20);
            assert.equal(opens, 1);
        }
    } finally {
        host.close();
    }
}

console.log("DSU discovery, QR coexistence and stream reconnect passed");
