// Phone remote protocol (spec 06b), shared by the game page and the phone controller page.
//
// Setup messages (join, offer, answer, ICE candidates) travel through a signalling mailbox:
// `rewiind serve --phone` locally, or a hosted service when deployed. Input then travels
// directly from the phone to the game page over an unordered WebRTC data channel that never
// retransmits, so one lost packet never holds up the next. Each state packet carries the whole
// controller state; the next packet repairs a lost one.

export const STATE = 1, PING = 2, PONG = 3, RUMBLE = 4;
export const STATE_BYTES = 40;
export const POINTER = 1, MOTION = 2, NUNCHUK = 4, GAMECUBE = 8;

// Wii Remote core buttons, as the guest sees them (spec 03c).
export const REMOTE = {
    two: 0x0001, one: 0x0002, b: 0x0004, a: 0x0008, minus: 0x0010, home: 0x0080,
    left: 0x0100, right: 0x0200, down: 0x0400, up: 0x0800, plus: 0x1000,
};
// What a phone holds as a Remote's buttons, for the menus. A GameCube controller has the same ones under other names.
export function menuButtons({ flags, remote = 0, gamecube = 0, stick }) {
    if (!(flags & GAMECUBE)) return remote;
    for (const name of ["a", "b", "left", "right", "up", "down"]) if (gamecube & GAMECUBE_BUTTONS[name]) remote |= REMOTE[name];
    const [x, y] = stick ?? [128, 128];
    if (Math.max(Math.abs(x - 128), Math.abs(y - 128)) < 70) return remote;
    if (Math.abs(x - 128) > Math.abs(y - 128)) return remote | (x < 128 ? REMOTE.left : REMOTE.right);
    return remote | (y < 128 ? REMOTE.down : REMOTE.up);
}

export const NUNCHUK_BUTTONS = { z: 1, c: 2 };
// GameCube buttons in the order of the shared input block (spec 06 section 2).
export const GAMECUBE_BUTTONS = {
    a: 1 << 0, b: 1 << 1, x: 1 << 2, y: 1 << 3, start: 1 << 4, left: 1 << 5, right: 1 << 6,
    down: 1 << 7, up: 1 << 8, z: 1 << 9, r: 1 << 10, l: 1 << 11,
};

// Unordered and unreliable for input; ordered and reliable for occasional control messages.
export const INPUT_CHANNEL = { ordered: false, maxRetransmits: 0 };
export const CONTROL_CHANNEL = { ordered: true };

// A site on the web has its own way for a page and its phones to meet (docs/web-demo.md).
export const rooms = globalThis.document?.querySelector('meta[name="rewiind-rooms"]')
    ? () => import("./phone-rooms.mjs") : undefined;

export function rtcConfiguration(iceServers = []) {
    return { iceServers, bundlePolicy: "max-bundle" };
}

export function neutralState() {
    return {
        seq: 0, flags: 0, remote: 0, nunchukButtons: 0, pointer: [0.5, 0.5],
        acceleration: [0, 0, 1], nunchuk: [128, 128], gamecube: 0,
        stick: [128, 128], cStick: [128, 128], triggers: [0, 0],
    };
}

// 40 bytes: type, flags, sequence, remote buttons, nunchuk buttons, pointer x/y (f32),
// acceleration x/y/z in g (f32), nunchuk stick, GameCube buttons, sticks and triggers.
export function encodeState(state, seq, out = new Uint8Array(STATE_BYTES)) {
    const view = new DataView(out.buffer, out.byteOffset, STATE_BYTES);
    out.fill(0);
    out[0] = STATE;
    out[1] = state.flags;
    view.setUint16(2, seq & 0xffff, true);
    view.setUint16(4, state.remote, true);
    out[6] = state.nunchukButtons;
    view.setFloat32(8, state.pointer[0], true);
    view.setFloat32(12, state.pointer[1], true);
    for (let i = 0; i < 3; i++) view.setFloat32(16 + 4 * i, state.acceleration[i], true);
    out[28] = state.nunchuk[0];
    out[29] = state.nunchuk[1];
    view.setUint16(30, state.gamecube, true);
    out.set([state.stick[0], state.stick[1], state.cStick[0], state.cStick[1], state.triggers[0], state.triggers[1]], 32);
    return out;
}

export function decodeState(bytes) {
    if (bytes.length < STATE_BYTES || bytes[0] !== STATE) return;
    const view = new DataView(bytes.buffer, bytes.byteOffset, STATE_BYTES);
    const float = offset => {
        const value = view.getFloat32(offset, true);
        return Number.isFinite(value) ? value : 0;
    };
    return {
        seq: view.getUint16(2, true),
        flags: bytes[1],
        remote: view.getUint16(4, true),
        nunchukButtons: bytes[6] & 3,
        pointer: [float(8), float(12)],
        acceleration: [float(16), float(20), float(24)],
        nunchuk: [bytes[28], bytes[29]],
        gamecube: view.getUint16(30, true) & 0xfff,
        stick: [bytes[32], bytes[33]],
        cStick: [bytes[34], bytes[35]],
        triggers: [bytes[36], bytes[37]],
    };
}

// Whether 16-bit sequence `seq` comes after `last`, across wrap-around.
export function newer(seq, last) {
    return last === undefined || ((seq - last) & 0xffff) - 1 < 0x7fff;
}

export function toBase64(bytes) {
    return btoa(String.fromCharCode(...bytes));
}

export function fromBase64(text) {
    return Uint8Array.from(atob(text), character => character.charCodeAt(0));
}

// A mailbox client: `send` posts one JSON message and `receive` long-polls for the next batch.
export function mailbox(base, headers) {
    const common = { "ReWiind-Phone": "1", ...headers };
    return {
        async send(message) {
            const response = await fetch(base + "send", {
                method: "POST", headers: { ...common, "Content-Type": "application/json" },
                body: JSON.stringify(message), cache: "no-store",
            });
            if (!response.ok) throw Object.assign(new Error(`signalling ${response.status}`), { status: response.status });
        },
        async receive(signal) {
            const response = await fetch(base + "recv", { headers: common, cache: "no-store", signal });
            if (!response.ok) throw Object.assign(new Error(`signalling ${response.status}`), { status: response.status });
            return response.json();
        },
    };
}

// Browsers hide local addresses behind mDNS names (`<uuid>.local`). Phones usually resolve
// them, but some networks block multicast DNS; when the page knows its own network address,
// it also offers the candidate with that address so the phone can reach it either way.
export function withAddress(candidate, address) {
    if (!candidate?.candidate || !address) return;
    const parts = candidate.candidate.split(" ");
    if (parts.length < 8 || !parts[4].endsWith(".local") || parts[7] !== "host") return;
    parts[4] = address;
    return { ...candidate, candidate: parts.join(" ") };
}
