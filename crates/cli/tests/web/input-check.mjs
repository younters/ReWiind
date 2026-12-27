// Spec 09 section 6 item 4 without hardware: a fake Wii Remote behind the WebHID relay drives
// the shared 03f driver inside the machine wasm, two gamepads feed ports 1 and 2, and the
// browser's input recording replays headless to the same frames. Spec 06 section 7.5: Remote 3's
// entry carries accelerations (clamped in the recording) and the extension requests 1, 2, 2, 1,
// which record as one boot line and three numbered remote-extension lines.
// Usage: node input-check.mjs SITE DISC OUTPUT_PREFIX
import { closeSync, openSync, readFileSync, readSync, statSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const [site, disc, prefix] = process.argv.slice(2);
const load = name => import(pathToFileURL(resolve(site, name)).href);
const { instantiate } = await load("machine.mjs");
const { HID_CONNECTED, HID_REPORT, allocateHidRing, hidRing, parsePacket } = await load("hid-ring.mjs");
const { padSlots } = await load("gamepads.mjs");

const assert = (condition, message) => { if (!condition) throw new Error(message); };
const hex = bytes => [...bytes].map(b => b.toString(16).padStart(2, "0")).join(" ");

const size = statSync(disc).size;
const source = {
    open: name => (name ? -1 : 0),
    size: () => size,
    read(_, offset, output) {
        const fd = openSync(disc, "r");
        try {
            return readSync(fd, output, 0, output.length, offset) === output.length;
        } finally {
            closeSync(fd);
        }
    },
};
const module = await WebAssembly.compile(readFileSync(resolve(site, "alchemii-game.wasm")));

// Gamepad slots follow connection order.
const slots = padSlots();
assert(slots.connect({ index: 3, id: "pad A" }) === 0 && slots.connect({ index: 1, id: "pad B" }) === 1,
    "gamepads take slots in the order they connect");

// The page side of the relay: a fake remote answers the driver like a real one.
const hidIn = hidRing(allocateHidRing());
const hidOut = hidRing(allocateHidRing());
const sent = [];
const fakeRemote = report => {
    const [id] = report;
    sent.push(report);
    const reply = (...bytes) => hidIn.write(HID_REPORT, 7, new Uint8Array(bytes));
    if (id === 0x17) {
        // Calibration read: two blocks, both with zero 512 and one g 616.
        const block = [0x80, 0x80, 0x80, 0x00, 0x9a, 0x9a, 0x9a, 0x00, 0x40];
        block.push(block.reduce((sum, byte) => (sum + byte) & 255, 0x55));
        const both = [...block, ...block];
        const address = (report[3] << 8) | report[4];
        if (address === 0x0016) {
            reply(0x21, 0, 0, 0xf0, 0x00, 0x16, ...both.slice(0, 16));
            reply(0x21, 0, 0, 0x30, 0x00, 0x26, ...both.slice(16), ...new Array(12).fill(0));
        } else {
            reply(0x21, 0, 0, 0xf7, report[3], report[4], ...new Array(16).fill(0));
        }
    } else if (id === 0x16) {
        reply(0x22, 0, 0, 0x16, 0);
    } else if (id === 0x15) {
        reply(0x20, 0, 0, 0x00, 0, 0, 0xc0);
    }
};
hidIn.write(HID_CONNECTED, 7, new TextEncoder().encode("Nintendo RVL-CNT-01"));

const { INPUT_ENTRY_BYTES } = await load("shared.mjs");
const entryBytes = INPUT_ENTRY_BYTES - 1;
const entries = new Uint8Array(8 * entryBytes);
const present = new Uint8Array(8);
const remote2 = 5 * entryBytes;
const pointer = new DataView(entries.buffer);
present[5] = 1;
entries[remote2 + 2] = 1;
pointer.setFloat32(remote2 + 4, 0.0625, true);
pointer.setFloat32(remote2 + 8, 0.8125, true);
// Remote 1 is the fake real Remote, which ignores its entry; Remote 3 has none.
const remote3 = 6 * entryBytes;
present[6] = 1;
for (const stick of [12, 13, 15, 16]) entries[remote3 + stick] = 128;
entries[remote3 + 23] = 3;
[0.5, -4, 1, 0, 2.5, 1].forEach((g, i) => pointer.setFloat32(remote3 + (i < 3 ? 24 : 28) + 4 * i, g, true));
const setPad = (port, buttons, stickX) => {
    present[port] = 1;
    entries.set([buttons & 255, buttons >> 8, stickX, 128, 128, 128, 0, 0, 0, 0], port * entryBytes);
};
let rumbleMask = 0;
const outputs = new Map();
const run = async options => instantiate(module, source, { frame_hashes: true, capture: true, ...options }, {
    input(index, output) {
        output.set(entries.subarray(index * entryBytes, (index + 1) * entryBytes));
        return present[index];
    },
    hidRead: output => hidIn.read(output),
    hidWrite(device, id, data) {
        const payload = new Uint8Array(1 + data.length);
        payload[0] = id;
        payload.set(data, 1);
        return hidOut.write(HID_REPORT, device, payload) ? 0 : 1;
    },
    rumble: mask => { rumbleMask = mask; },
    send(kind, bytes) { outputs.set(kind, bytes.slice()); },
});

const live = await run({ live: true, frames: 8 });
for (let step = 0, field = 0; live.step(); step++) {
    const fields = live.metric(3);
    if (fields !== field) {
        field = fields;
        setPad(0, field % 3 === 1 ? 1 : 0, 64 + 20 * field);
        setPad(1, field % 2 ? 2 : 0, 200 - 10 * field);
        entries[remote3 + 36] = [0, 1, 2, 2, 1][field] ?? 0;
    }
    for (let length, packet = new Uint8Array(64); (length = hidOut.read(packet)) >= 0;) {
        const { device, payload } = parsePacket(packet.subarray(0, length));
        assert(device === 7, "output reports go to the device they came from");
        fakeRemote(payload.slice());
    }
}
live.record();
live.finish();
const script = new TextDecoder().decode(outputs.get(7));
const liveFrames = outputs.get(2);
writeFileSync(`${prefix}-input.txt`, script);
writeFileSync(`${prefix}-live-frames.json`, liveFrames);

// Setup begins with the LEDs of remote 1 and the calibration read (spec 03f section 3).
assert(hex(sent[0]) === "11 10", `first output report ${hex(sent[0] ?? [])}`);
assert(hex(sent[1]) === "17 00 00 00 16 00 14", `second output report ${hex(sent[1] ?? [])}`);
assert(sent.some(report => report[0] === 0x13), "the IR camera is enabled through WebHID output reports");
assert(script.includes(" 1 "), `the recording names port 2:\n${script}`);
assert(/^\d+ remote 2 - 0\.0625 0\.8125 0 0 1 picture\b/m.test(script),
    "the browser recording preserves picture coordinates and kind");
assert(rumbleMask === 0, "no motor runs without guest rumble");
assert(/^\d+ remote 3 - - 0\.5 -3 1 nunchuk-accel 0 2 1$/m.test(script),
    `the recording carries clamped Remote and Nunchuk acceleration:\n${script}`);
assert(/^remote-extension 3 nunchuk$/m.test(script), "the recording starts from the boot extension");
const plugs = [...script.matchAll(/^\d+ remote-extension 3 (\w+)$/gm)].map(match => match[1]);
assert(plugs.join() === "none,nunchuk,none", `extension changes recorded once each: ${plugs}`);

outputs.clear();
const replay = await run({ script, frames: 8 });
while (replay.step()) { /* run to the frame limit */ }
replay.finish();
const replayFrames = outputs.get(2);
writeFileSync(`${prefix}-replay-frames.json`, replayFrames);
assert(Buffer.compare(Buffer.from(liveFrames), Buffer.from(replayFrames)) === 0,
    "the recorded browser session replays to identical frames");
console.log(JSON.stringify({ outputReports: sent.length, scriptLines: script.trim().split("\n").length }));
