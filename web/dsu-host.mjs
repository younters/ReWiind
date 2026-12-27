// The loopback DSU relay and the title page's controller mapping (spec 06c §§1, 3–4).
import { GAMECUBE_BUTTONS, REMOTE } from "./phone-link.mjs";

const KEY = "alchemii-dsu";
const BASE = "/__alchemii/dsu/";
const ACCESS = { "Alchemii-Phone": "1" };
const FRAME_BYTES = 81;
export const STALE_MS = 500;
const SLOTS = [0, 1, 2, 3];
export const EXTENSION_REQUEST = { none: 1, nunchuk: 2, classic: 3 };
const clamp = (value, min, max) => Math.max(min, Math.min(max, value));

export function preferences(saved = {}) {
    return {
        address: typeof saved?.address === "string" ? saved.address.trim() : "",
        slots: SLOTS.map(slot => {
            const row = saved?.slots?.[slot];
            const choose = (value, choices, fallback) => choices.includes(value) ? value : fallback;
            const sensitivity = row?.sensitivity;
            const bounds = row?.touchBounds;
            return {
                enabled: row?.enabled !== false,
                target: row?.target === "gamecube" ? "gamecube" : "remote",
                player: choose(row?.player, SLOTS, slot),
                extension: choose(row?.extension, ["page", "none", "nunchuk", "classic"], "page"),
                motion: row?.motion !== false,
                sign: (row?.sign ?? saved?.sign) === -1 ? -1 : 1,
                turned: (row?.turned ?? saved?.turned) === true,
                pointer: choose(row?.pointer, ["off", "gyro", "touch"], "off"),
                sensitivity: Number.isFinite(sensitivity) ? clamp(sensitivity, 0.5, 2) : 1,
                invertX: row?.invertX === true,
                invertY: row?.invertY === true,
                touchBounds: Array.isArray(bounds) && bounds.length === 4
                    && bounds.every(n => Number.isInteger(n) && n >= 0 && n <= 65535)
                    && bounds[0] < bounds[2] && bounds[1] < bounds[3] ? bounds : null,
            };
        }),
    };
}

export function conflictingSlots(slots) {
    const assigned = new Map();
    const conflicts = new Set();
    slots.forEach(({ enabled, target, player }, slot) => {
        if (!enabled) return;
        const key = target + player;
        if (assigned.has(key)) {
            conflicts.add(assigned.get(key));
            conflicts.add(slot);
        } else {
            assigned.set(key, slot);
        }
    });
    return conflicts;
}

// At most one incomplete frame is retained between reads.
export function frameReader(onFrame) {
    const pending = new Uint8Array(FRAME_BYTES);
    let length = 0;
    return bytes => {
        while (bytes.length) {
            const count = Math.min(FRAME_BYTES - length, bytes.length);
            pending.set(bytes.subarray(0, count), length);
            length += count;
            bytes = bytes.subarray(count);
            if (length === FRAME_BYTES) {
                onFrame(pending[0], pending.subarray(1));
                length = 0;
            }
        }
    };
}

export const stickAxis = raw => (raw - 128) / (raw < 128 ? 128 : 127);
export const stickByte = value => Math.round(128 + (value < 0 ? 128 : 127) * clamp(value, -1, 1));

export function decodePad(body) {
    if (body.length !== 80 || body[0] > 3 || body[1] !== 2 || body[11] !== 1) return;
    const view = new DataView(body.buffer, body.byteOffset, body.byteLength);
    const floats = offset => [0, 4, 8].map(i => view.getFloat32(offset + i, true));
    const accel = floats(56);
    const gyro = floats(68);
    if (![...accel, ...gyro].every(Number.isFinite)) return;
    const [b1, b2] = body.subarray(16, 18);
    const bits = (value, names) => names.map((name, i) => [name, !!(value & (128 >> i))]);
    return {
        slot: body[0],
        buttons: Object.fromEntries([
            ...bits(b1, ["left", "down", "right", "up", "options", "r3", "l3", "share"]),
            ...bits(b2, ["y", "b", "a", "x", "r1", "l1", "r2", "l2"]),
            ["home", body[18] === 1],
        ]),
        sticks: Array.from(body.subarray(20, 24), stickAxis),
        triggers: [body[35], body[34]],
        analog: [body[30], body[29]],
        touches: [36, 42].filter(offset => body[offset] === 1).map(offset => ({
            id: body[offset + 1],
            point: [view.getUint16(offset + 2, true), view.getUint16(offset + 4, true)],
        })),
        accel, gyro,
    };
}

const dpad = ["left", "right", "down", "up"];
const face = ["a", "b", "x", "y"];
const gcBits = [
    ...[...face, ...dpad].map(name => [name, GAMECUBE_BUTTONS[name]]),
    ["options", GAMECUBE_BUTTONS.start], ["r1", GAMECUBE_BUTTONS.z],
    ["r2", GAMECUBE_BUTTONS.r], ["l2", GAMECUBE_BUTTONS.l],
];
const remoteBits = [
    ...["a", "b", ...dpad].map(name => [name, REMOTE[name]]),
    ["x", REMOTE.two], ["y", REMOTE.one], ["options", REMOTE.plus], ["share", REMOTE.minus],
];
// Classic buttons in the browser input entry's order (spec 06 §7.1).
const classicBits = [...face, "options", ...dpad, "r1", "r2", "l2", "l1", "share"]
    .map((name, i) => [name, 1 << i]);
const buttonMask = (report, bits) => bits.reduce((mask, [name, bit]) => mask | (report.buttons[name] ? bit : 0), 0);

export function mapGameCube(report) {
    return { buttons: buttonMask(report, gcBits), sticks: report.sticks, triggers: report.triggers, analog: report.analog };
}

export function mapAcceleration([x, y, z], { sign, turned }) {
    const side = turned ? -sign : sign;
    return [side * z, side * x, sign * y].map(axis => clamp(axis, -3, 3) || 0);
}

export function calibrateMotion(sample, now) {
    if (!fresh(sample, now)) throw new Error("Wait for a fresh motion report.");
    const [x, y, z] = sample.report.accel;
    const norm = Math.hypot(x, y, z);
    if (norm < 0.75 || norm > 1.25 || Math.hypot(...sample.report.gyro) > 15) {
        throw new Error("Hold the controller steady near 1 g.");
    }
    if (Math.abs(y) <= Math.max(Math.abs(x), Math.abs(z)) || Math.abs(y) < 0.7 * norm) {
        throw new Error("Lay the controller flat, buttons up.");
    }
    return y < 0 ? -1 : 1;
}

export function mapRemote(report, extension, config) {
    const classic = extension === "classic";
    const nunchuk = extension === "nunchuk";
    return {
        buttons: (report.buttons.home ? REMOTE.home : 0) | (classic ? 0 : buttonMask(report, remoteBits)),
        sticks: classic ? report.sticks : nunchuk ? report.sticks.slice(0, 2) : [],
        triggers: classic ? report.triggers : [],
        nunchukButtons: nunchuk ? Number(report.buttons.l2) | (Number(report.buttons.l1) << 1) : 0,
        classicButtons: classic ? buttonMask(report, classicBits) : 0,
        acceleration: config.motion ? mapAcceleration(report.accel, config) : undefined,
    };
}

export function touchBounds(first, second) {
    const [x, y] = first;
    const [u, v] = second;
    if (x === u || y === v) throw new Error("Use opposite corners with different X and Y coordinates.");
    return [Math.min(x, u), Math.min(y, v), Math.max(x, u), Math.max(y, v)];
}

export class DsuPointer {
    constructor() {
        this.clear();
    }

    clear() {
        this.recenter();
        this.touchId = undefined;
    }

    recenter() {
        this.time = undefined;
        this.angles = [0, 0];
    }

    update({ gyro, touches }, now, config) {
        if (config.pointer === "gyro") {
            const delta = now - this.time;
            const dt = delta > 0 && delta <= 100 ? delta / 1000 : 0;
            this.time = now;
            this.angles[0] += gyro[1] * dt;
            this.angles[1] += gyro[0] * dt;
        } else if (config.pointer === "touch") {
            this.touchId = (this.touchId === undefined ? touches[0]
                : touches.find(touch => touch.id === this.touchId))?.id;
        }
    }

    point({ touches }, config) {
        let position;
        if (config.pointer === "gyro") {
            position = [0.5 - this.angles[0] / 34, 0.5 - this.angles[1] / 26];
        } else if (config.pointer === "touch" && config.touchBounds) {
            const contact = touches.find(touch => touch.id === this.touchId);
            if (contact) {
                const [left, top, right, bottom] = config.touchBounds;
                position = [(contact.point[0] - left) / (right - left), (contact.point[1] - top) / (bottom - top)];
                if (!position.every(value => value >= 0 && value <= 1)) return;
            }
        }
        const point = position?.map((value, axis) => {
            const inverted = axis === 0 ? config.invertX : config.invertY;
            return 0.5 + (value - 0.5) * config.sensitivity * (inverted ? -1 : 1);
        });
        if (point?.every(value => value >= 0 && value <= 1)) return point;
    }
}

export const fresh = (sample, now) => !!sample && now - sample.time < STALE_MS;

export function assignTargets(configs, samples, now) {
    const gamecube = Array(4), remote = Array(4);
    const conflicts = conflictingSlots(configs);
    configs.forEach((config, slot) => {
        const sample = samples[slot];
        if (!config.enabled || conflicts.has(slot) || !fresh(sample, now)) return;
        (config.target === "gamecube" ? gamecube : remote)[config.player] = { ...sample, config, slot };
    });
    return { gamecube, remote };
}

// A live explicit choice persists through a silent pad. A new QR or page request can take
// effect while the pad is silent, and changing the relay selection or assignment drops the latch.
export function remoteExtension(page, config, selection, live, previous, pageChanged) {
    const kind = config?.extension;
    if (!kind || kind === "page") return { kind: page };
    if (live) return { kind, selection };
    if (!pageChanged && previous?.kind === kind && previous.selection === selection) return previous;
    return { kind: page };
}

export function dsuHost({ changed, mount }) {
    let saved;
    try { saved = JSON.parse(localStorage.getItem(KEY)); } catch { /* optional storage */ }
    const settings = preferences(saved);
    const save = () => { try { localStorage.setItem(KEY, JSON.stringify(settings)); } catch { /* optional storage */ } };
    const samples = SLOTS.map(() => undefined);
    const pointers = SLOTS.map(() => new DsuPointer());
    const corners = SLOTS.map(() => undefined);
    let paused = false, available = false, allowed = true, auto = false, blocked = false;
    let selection, session, expiry, updating = false;
    const panel = buildPanel(settings, { select, edit, calibrate, captureCorner, recenter });

    const enabledSlots = () => settings.slots.flatMap((config, slot) => config.enabled ? [slot] : []);
    const matches = (state, text) => state.address === text
        && state.slots.filter(row => row.enabled).map(row => row.slot).join() === enabledSlots().join();
    const request = async (route, signal, body) => {
        const response = await fetch(BASE + route, {
            cache: "no-store", signal,
            ...(body ? { method: "POST", body: JSON.stringify(body) } : {}),
            headers: body ? { ...ACCESS, "Content-Type": "application/json" } : ACCESS,
        });
        if (!response.ok || response.headers.get("Content-Type")?.split(";")[0] !== "application/json") {
            const failure = await response.json().catch(() => ({}));
            throw new Error(failure.error || "DSU relay unavailable.");
        }
        return response.json();
    };

    function clear(slot, sourceChanged = false) {
        samples[slot] = undefined;
        pointers[slot].clear();
        if (sourceChanged) {
            corners[slot] = undefined;
            panel.cornerHint(slot);
        }
    }

    function expire() {
        clearTimeout(expiry);
        const now = performance.now();
        let next = Infinity, expired = false;
        samples.forEach((sample, slot) => {
            if (!sample) return;
            if (fresh(sample, now)) next = Math.min(next, sample.time + STALE_MS);
            else {
                clear(slot);
                expired = true;
            }
        });
        if (next < Infinity) expiry = setTimeout(expire, next - now);
        if (expired) changed();
    }

    function stop(sourceChanged) {
        session?.abort();
        session = undefined;
        clearTimeout(expiry);
        SLOTS.forEach(slot => clear(slot, sourceChanged));
    }

    function lost() {
        stop(true);
        selection = undefined;
        blocked = true;
        panel.status(undefined, "Disconnected · DSU selection changed in another tab.");
        refreshControls();
        changed();
    }

    function refreshControls() {
        panel.connection({ active: selection !== undefined && allowed, busy: updating, allowed });
    }

    async function select(text) {
        if (updating || !allowed) return;
        const conflicts = conflictingSlots(settings.slots);
        if (text && conflicts.size) {
            panel.conflicts(conflicts);
            return;
        }
        updating = true;
        stop(true);
        selection = undefined;
        blocked = false;
        panel.status(undefined, text ? "Connecting…" : "Disconnecting…");
        refreshControls();
        changed();
        try {
            const state = await request("connect", undefined, { address: text, slots: enabledSlots() });
            settings.address = text;
            save();
            if (state.address) {
                selection = state.selection_id;
                listen();
            }
            panel.status(state);
        } catch (error) {
            blocked = true;
            panel.status(undefined, error.message);
        } finally {
            updating = false;
            refreshControls();
        }
    }

    async function join() {
        if (!allowed || !available || !auto || updating || session || blocked || !settings.address) return;
        if (selection !== undefined) {
            listen();
            return;
        }
        if (conflictingSlots(settings.slots).size) {
            panel.conflicts(conflictingSlots(settings.slots));
            return;
        }
        updating = true;
        refreshControls();
        let state;
        try { state = await request("status"); } catch (error) { panel.status(undefined, error.message); }
        finally {
            updating = false;
            refreshControls();
        }
        if (!state || !allowed || !auto) return;
        if (matches(state, settings.address)) {
            selection = state.selection_id;
            panel.status(state);
            refreshControls();
            listen();
        } else if (state.address) {
            lost();
        } else {
            await select(settings.address);
        }
    }

    async function listen() {
        if (!allowed || session || selection === undefined) return;
        const controller = new AbortController();
        session = controller;
        const { signal } = controller;
        const expected = selection;
        const check = async () => {
            const state = await request("status", signal);
            if (signal.aborted) return false;
            if (state.selection_id !== expected || !matches(state, settings.address)) {
                lost();
                return false;
            }
            panel.status(state);
            return true;
        };
        let checking = false;
        const statusTimer = setInterval(async () => {
            if (checking || signal.aborted || !session) return;
            checking = true;
            try { await check(); } catch { /* retry alongside the stream */ }
            finally { checking = false; }
        }, 500);
        try {
            while (!signal.aborted) {
                try {
                    if (!await check()) break;
                    const response = await fetch(BASE + "stream", { cache: "no-store", headers: ACCESS, signal });
                    if (!response.ok || !response.body) throw new Error("DSU stream unavailable.");
                    // The selection can change after the status check and before this stream opens.
                    if (response.headers.get("Alchemii-DSU-Selection") !== String(expected)) {
                        await response.body.cancel();
                        if (!signal.aborted) lost();
                        break;
                    }
                    const reader = response.body.getReader();
                    let updated = false;
                    const feed = frameReader((kind, body) => {
                        const slot = body[0];
                        if (slot > 3) return;
                        if (kind === 2) {
                            clear(slot, true);
                            updated = true;
                        }
                        if (kind !== 1 || !settings.slots[slot].enabled) return;
                        const report = decodePad(body);
                        if (!report) return;
                        const time = performance.now();
                        if (!fresh(samples[slot], time)) pointers[slot].clear();
                        if (!paused) pointers[slot].update(report, time, settings.slots[slot]);
                        samples[slot] = { report, time };
                        updated = true;
                    });
                    try {
                        for (;;) {
                            const chunk = await reader.read();
                            if (chunk.done || signal.aborted) break;
                            feed(chunk.value);
                            if (updated) {
                                updated = false;
                                expire();
                                changed();
                            }
                        }
                    } finally {
                        reader.releaseLock();
                    }
                } catch { /* EOF and transient failures both release input and retry. */ }
                if (signal.aborted) break;
                clearTimeout(expiry);
                SLOTS.forEach(slot => clear(slot, true));
                panel.status(undefined, "DSU stream disconnected.");
                changed();
                await new Promise(resolve => setTimeout(resolve, 1000));
            }
        } finally {
            clearInterval(statusTimer);
            if (session === controller) session = undefined;
        }
    }

    function edit(slot, patch) {
        const before = settings.slots[slot];
        const next = settings.slots.map((row, index) => index === slot ? { ...row, ...patch } : row);
        const conflicts = conflictingSlots(next);
        panel.conflicts(conflicts);
        if (conflicts.has(slot) && (patch.enabled !== undefined || patch.target !== undefined || patch.player !== undefined)) {
            panel.sync(slot, before);
            return;
        }
        settings.slots = next;
        panel.sync(slot, next[slot]);
        save();
        if (before.target !== next[slot].target || before.player !== next[slot].player) clear(slot, true);
        if (before.pointer !== next[slot].pointer) pointers[slot].clear();
        if (before.enabled !== next[slot].enabled && selection !== undefined) {
            void select(settings.address);
        } else {
            changed();
        }
    }

    function calibrate(slot) {
        try {
            edit(slot, { sign: calibrateMotion(samples[slot], performance.now()) });
            panel.message(slot, "Motion calibrated.");
        } catch (error) { panel.message(slot, error.message); }
    }

    function captureCorner(slot) {
        const sample = samples[slot];
        const touch = fresh(sample, performance.now()) && sample.report.touches[0];
        if (!touch) {
            panel.message(slot, "Touch the corner in the DSU app first.");
            return;
        }
        const first = corners[slot];
        if (first) {
            try {
                const bounds = touchBounds(first, touch.point);
                corners[slot] = undefined;
                edit(slot, { touchBounds: bounds });
                panel.cornerHint(slot);
                panel.message(slot, "Touch calibrated.");
            } catch (error) { panel.message(slot, error.message); }
        } else {
            corners[slot] = touch.point;
            panel.cornerHint(slot, true);
            panel.message(slot, "Touch the opposite corner.");
        }
    }

    function recenter(slot) {
        const list = slot === undefined ? SLOTS : [slot];
        list.forEach(index => pointers[index].recenter());
        changed();
    }

    return {
        async probe() {
            if (available) return true;
            try {
                const state = await request("status");
                if (!Array.isArray(state?.slots) || state.slots.length !== SLOTS.length) return false;
                available = true;
                if (saved && typeof saved === "object") save();
                mount(panel.section);
                panel.status(undefined, state.address ? "Connect to use the DSU relay." : "Disconnected.");
                refreshControls();
                void join();
                return true;
            } catch { return false; }
        },
        get available() { return available; },
        open() { panel.section.open = true; },
        setSession(useDsu, reconnect) {
            allowed = useDsu;
            auto = reconnect;
            if (!allowed) {
                stop(true);
                panel.status(undefined, "DSU is available in live play.");
            } else {
                if (selection !== undefined) listen();
                else void join();
            }
            refreshControls();
        },
        recenter,
        pause(value) {
            if (paused === value) return;
            paused = value;
            pointers.forEach(pointer => pointer.clear());
        },
        targets(now) {
            const snapshot = assignTargets(settings.slots, samples, now);
            snapshot.remote.forEach(source => {
                source.point = paused ? undefined : pointers[source.slot].point(source.report, source.config);
            });
            const assigned = Array(4);
            if (selection !== undefined && allowed) {
                const conflicts = conflictingSlots(settings.slots);
                settings.slots.forEach((config, slot) => {
                    if (config.enabled && config.target === "remote" && !conflicts.has(slot)) {
                        assigned[config.player] = { config, selection: `${selection}:${slot}` };
                    }
                });
            }
            return { ...snapshot, assigned };
        },
    };
}

function element(tag, properties = {}, ...children) {
    const node = Object.assign(document.createElement(tag), properties);
    node.append(...children);
    return node;
}

function buildPanel(settings, actions) {
    const address = element("input", {
        className: "dsu-address", value: settings.address, placeholder: "127.0.0.1:26760",
        spellcheck: false, autocomplete: "off",
    });
    address.setAttribute("aria-label", "DSU server address");
    const connect = element("button", { type: "button" }, "Connect");
    const disconnect = element("button", { type: "button", hidden: true }, "Disconnect");
    const submit = () => {
        const text = address.value.trim();
        if (text) actions.select(text);
    };
    connect.onclick = submit;
    disconnect.onclick = () => actions.select("");
    address.onkeydown = event => {
        if (event.key === "Enter" && !connect.disabled) submit();
    };
    const status = element("p", { className: "phone-note", role: "status" }, "Disconnected.");
    const rows = settings.slots.map((config, slot) => {
        const live = element("span", { className: "phone-note" }, "Disconnected");
        const message = element("p", { className: "phone-note", role: "status" });
        const conflict = element("p", { className: "dsu-conflict", role: "status", hidden: true }, "Target conflicts with another enabled slot.");
        const controls = {};
        const input = (key, label, properties, options) => {
            const control = options
                ? element("select", properties, ...options.map(([value, name]) => element("option", { value }, name)))
                : element("input", properties);
            controls[key] = control;
            control.onchange = () => {
                const value = control.type === "checkbox" ? control.checked
                    : key === "player" ? Number(control.value)
                : key === "sensitivity" ? clamp(Number.isFinite(control.valueAsNumber) ? control.valueAsNumber : 1, 0.5, 2)
                    : control.value;
                actions.edit(slot, { [key]: value });
            };
            return element("label", {}, label, " ", control);
        };
        const button = (label, action) => element("button", { type: "button", onclick: () => action(slot) }, label);
        const corner = button("Capture first touch corner", actions.captureCorner);
        const remote = element("div", { className: "dsu-controls" },
            input("extension", "Extension", {}, [["page", "Page"], ["none", "None"], ["nunchuk", "Nunchuk"], ["classic", "Classic"]]),
            input("motion", "Motion", { type: "checkbox" }),
            button("Calibrate motion", actions.calibrate),
            input("turned", "Other landscape side", { type: "checkbox" }),
            input("pointer", "Pointer", {}, [["off", "Off"], ["gyro", "Gyro"], ["touch", "Touch"]]),
            input("sensitivity", "Sensitivity", { type: "number", min: "0.5", max: "2", step: "any" }),
            input("invertX", "Invert X", { type: "checkbox" }),
            input("invertY", "Invert Y", { type: "checkbox" }),
            button("Recenter", actions.recenter), corner);
        const field = element("fieldset", {},
            element("legend", {}, `Slot ${slot + 1} · `, live),
            element("div", { className: "dsu-controls" },
                input("enabled", "Enabled", { type: "checkbox" }),
                input("target", "Target", {}, [["remote", "Wii Remote"], ["gamecube", "GameCube"]]),
                input("player", "Player", {}, SLOTS.map(n => [n, String(n + 1)]))),
            conflict, remote, message);
        const sync = config => {
            for (const [key, control] of Object.entries(controls)) {
                if (control.type === "checkbox") control.checked = config[key];
                else control.value = config[key];
            }
            remote.hidden = config.target !== "remote";
            corner.hidden = config.pointer !== "touch";
        };
        sync(config);
        return { field, live, sync, conflict, message, corner, enabled: controls.enabled };
    });
    const section = element("details", { className: "dsu", open: !!settings.address },
        element("summary", {}, "DSU motion app"),
        element("div", { className: "dsu-row" }, address, connect, disconnect), status, ...rows.map(row => row.field));
    return {
        section,
        sync(slot, config) { rows[slot].sync(config); },
        connection({ active, busy, allowed }) {
            connect.disabled = busy || !allowed;
            disconnect.hidden = !active && !busy;
            disconnect.disabled = busy || !allowed;
            address.disabled = busy;
            rows.forEach(row => { row.enabled.disabled = busy; });
        },
        status(state, note) {
            status.textContent = note ?? state?.error ?? (state?.address
                ? `${state.receiving ? "Receiving from" : "Waiting for"} ${state.address}.` : "Disconnected.");
            const labels = { disabled: "Disabled", waiting: "Waiting", receiving: "Receiving", disconnected: "Disconnected" };
            rows.forEach(({ live }, slot) => {
                const row = state?.slots?.[slot];
                live.textContent = (row?.enabled ? labels[row.state] : settings.slots[slot].enabled ? "Disconnected" : "Disabled")
                    + (row?.battery ? ` · ${row.battery.replaceAll("_", " ")}` : "");
            });
        },
        conflicts(conflicts) {
            rows.forEach(({ conflict }, slot) => { conflict.hidden = !conflicts.has(slot); });
        },
        message(slot, text) { rows[slot].message.textContent = text; },
        cornerHint(slot, second) {
            rows[slot].corner.textContent = second ? "Capture opposite touch corner" : "Capture first touch corner";
        },
    };
}
