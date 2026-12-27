// Browser game controllers (spec 09 section 4): every connected gamepad takes a slot, which
// drives GameCube port and Wii Remote 1-4; standard pads use the default bindings and other
// pads the mapping learned for their identifier.

// Controller inputs the bindings name, as on the desktop (README).
export const padSources = [
    "a", "b", "x", "y", "menu", "left", "right", "down", "up", "right_shoulder",
    "right_trigger", "left_trigger", "left_x", "left_y", "right_x", "right_y", "left_shoulder",
    "options", "home", "left_stick",
];

// The standard mapping's button and axis numbers (W3C Gamepad, "standard" layout).
const standard = {
    a: { button: 0 }, b: { button: 1 }, x: { button: 2 }, y: { button: 3 },
    menu: { button: 9 }, options: { button: 8 }, home: { button: 16 },
    left: { button: 14 }, right: { button: 15 }, down: { button: 13 }, up: { button: 12 },
    right_shoulder: { button: 5 }, left_shoulder: { button: 4 },
    right_trigger: { button: 7 }, left_trigger: { button: 6 }, left_stick: { button: 10 },
    left_x: { axis: 0, sign: 1 }, left_y: { axis: 1, sign: -1 },
    right_x: { axis: 2, sign: 1 }, right_y: { axis: 3, sign: -1 },
};

// Reads one source from a pad with a mapping: a button's value 0..1, or an axis -1..1 (up and
// right positive). A button mapped to an axis reads the axis in its direction, 0..1.
export function readSource(pad, map, name) {
    const entry = map[name];
    if (!pad || !entry) return 0;
    if (entry.axis !== undefined) {
        const value = (pad.axes[entry.axis] ?? 0) * (entry.sign ?? 1);
        return name.endsWith("_x") || name.endsWith("_y") ? value : Math.max(0, value);
    }
    return pad.buttons[entry.button]?.value ?? 0;
}

// The mapping a pad uses: the standard one, the one learned for its identifier, or for an
// unknown non-standard pad the standard numbers as a guess.
export function padMapping(pad, learned) {
    if (pad?.mapping !== "standard" && learned?.[pad?.id]) return learned[pad.id];
    return standard;
}

// Each connected pad's inputs in the bindings' order (`padSources`), for the Rune shell's
// menus, which map them as the desktop does (alchemii_gui::pads).
export function padSamples(pads, learned) {
    return [...pads].filter(Boolean).map(pad => {
        const map = padMapping(pad, learned);
        return padSources.map(name => readSource(pad, map, name));
    });
}

// A Wii Remote's core buttons (the input entry's word, as real-remote's parse_core_buttons
// reads them): D-pad, +, 2, 1, B, A, − and HOME.
export const REMOTE = {
    left: 0x100, right: 0x200, down: 0x400, up: 0x800, plus: 0x1000,
    two: 0x1, one: 0x2, b: 0x4, a: 0x8, minus: 0x10, home: 0x80,
};

// The core buttons in a real Remote's input report (report ID, then the report's bytes), or
// undefined for a report without them. Status, read and acknowledge replies (0x20-0x22) and the
// data reports 0x30-0x37 start with them.
export function reportButtons(reportId, data) {
    const carries = (reportId >= 0x20 && reportId <= 0x22) || (reportId >= 0x30 && reportId <= 0x37);
    if (!carries || data.length < 2) return undefined;
    return ((data[0] << 8) | data[1]) & 0x1f9f;
}

// A Remote's buttons as a pad sample for the menus (`padSamples` order), held upright: the
// D-pad moves, A selects, + selects too, B goes back, HOME is HOME, − is options.
export function remoteSample(word) {
    const sample = padSources.map(() => 0);
    const set = (name, bit) => { if (word & bit) sample[padSources.indexOf(name)] = 1; };
    set("a", REMOTE.a);
    set("b", REMOTE.b);
    set("menu", REMOTE.plus);
    set("left", REMOTE.left);
    set("right", REMOTE.right);
    set("down", REMOTE.down);
    set("up", REMOTE.up);
    set("options", REMOTE.minus);
    set("home", REMOTE.home);
    return sample;
}

export function isStandard(pad) {
    return pad?.mapping === "standard";
}

// Slots in connection order: the slot named for a pad in `preferred` (by identifier), else the
// lowest free one.
export function padSlots(preferred = []) {
    const slots = [undefined, undefined, undefined, undefined];
    return {
        slots,
        connect(pad) {
            if (slots.includes(pad.index)) return slots.indexOf(pad.index);
            const wanted = preferred.findIndex(entry => entry && pad.id.toLowerCase().includes(String(entry).toLowerCase()));
            const free = index => index >= 0 && index < 4 && slots[index] === undefined;
            const reserved = index => !!preferred[index];
            let slot = free(wanted) ? wanted : -1;
            if (slot < 0) slot = [0, 1, 2, 3].find(index => free(index) && !reserved(index)) ?? -1;
            if (slot < 0) slot = [0, 1, 2, 3].find(free) ?? -1;
            if (slot >= 0) slots[slot] = pad.index;
            return slot;
        },
        disconnect(pad) {
            const slot = slots.indexOf(pad.index);
            if (slot >= 0) slots[slot] = undefined;
            return slot;
        },
        pad(slot, pads) {
            const index = slots[slot];
            return index === undefined ? undefined : pads[index] ?? undefined;
        },
    };
}

// Learn mode: records, source by source, the first button pressed or axis moved past half way
// from where it rested when the step began.
export function learner(pad) {
    const rest = { axes: [...pad.axes], buttons: pad.buttons.map(button => button.value) };
    let index = 0;
    const map = {};
    const settle = new Set();
    return {
        get source() { return padSources[index]; },
        get done() { return index >= padSources.length; },
        map,
        skip() { index++; },
        // Returns true when the current source was recorded.
        sample(current) {
            if (index >= padSources.length) return false;
            const held = new Set();
            current.buttons.forEach((button, number) => {
                if (button.value - rest.buttons[number] > 0.5) held.add(`b${number}`);
            });
            current.axes.forEach((value, number) => {
                const moved = value - rest.axes[number];
                if (Math.abs(moved) > 0.5) held.add(`a${number}${moved > 0 ? "+" : "-"}`);
            });
            for (const key of settle) if (!held.has(key)) settle.delete(key);
            const fresh = [...held].find(key => !settle.has(key));
            if (!fresh) return false;
            for (const key of held) settle.add(key);
            const name = padSources[index];
            if (fresh[0] === "b") {
                map[name] = { button: Number(fresh.slice(1)) };
            } else {
                // Sticks are learned by pushing right or up, other inputs by pressing, so the
                // direction moved reads positive.
                map[name] = { axis: Number(fresh.slice(1, -1)), sign: fresh.endsWith("+") ? 1 : -1 };
            }
            index++;
            return true;
        },
    };
}

// What learn mode asks for next, for people.
export function learnPrompt(name) {
    return name.endsWith("_x") ? `Push ${name.replace("_x", " stick")} right`
        : name.endsWith("_y") ? `Push ${name.replace("_y", " stick")} up`
            : `Press ${name.replaceAll("_", " ")}`;
}

// Plays or stops the pad's motor following the guest; returns the time it was last started.
export function driveRumble(pad, on, started, now) {
    const actuator = pad?.vibrationActuator;
    if (!actuator) return undefined;
    if (!on) {
        if (started !== undefined) actuator.reset?.();
        return undefined;
    }
    if (started === undefined || now - started > 500) {
        actuator.playEffect?.("dual-rumble", {
            duration: 1000, strongMagnitude: 0.75, weakMagnitude: 0.75,
        })?.catch?.(() => {});
        return now;
    }
    return started;
}

// Which source plays each Wii Remote and GameCube port (spec 06d): the browser's mirror of
// `alchemii_gui::ports::resolve`, checked against the same vectors
// (crates/gui/tests/ports-vectors.json). `saved` is the controls' `controller_ports`; `live`
// lists gamepads by index ({name} or null), keyboard, real_remotes and phones (four flags
// each) and DSU routes ({server, slot, target: "r1".."g4" or null, live}). Each port gets
// {main, keyboard, phone}, main being "pad<index>", "dsu<server>.<slot>", "real<slot>" or null.
const PORTS = 4;

export function portSource(value) {
    if (value === "off" || value === "keyboard") return value;
    if (value && typeof value === "object") {
        const small = (n, max) => Number.isInteger(n) && n >= 0 && n < max ? n : undefined;
        if (typeof value.gamepad === "string" && value.gamepad.trim()) {
            return { gamepad: value.gamepad.trim(), nth: small(value.nth, 16) ?? 0 };
        }
        if (Array.isArray(value.dsu) && value.dsu.length === 2) {
            const [server, slot] = value.dsu.map(n => small(n, 4));
            if (server !== undefined && slot !== undefined) return { dsu: [server, slot] };
        }
        if (small(value.real_remote, 4) !== undefined) return { real_remote: value.real_remote };
        if (small(value.phone, 4) !== undefined) return { phone: value.phone };
    }
    return "auto";
}

const sameSource = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const isDevice = source => source !== "auto" && source !== "off";

export function readPorts(saved, slots) {
    const ports = { remote: Array(PORTS).fill("auto"), gamecube: Array(PORTS).fill("auto") };
    if (saved && typeof saved === "object" && !Array.isArray(saved)) {
        for (const kind of ["remote", "gamecube"]) {
            const list = Array.isArray(saved[kind]) ? saved[kind] : [];
            for (let i = 0; i < PORTS; i++) {
                let source = portSource(list[i]);
                if (kind === "gamecube" && (source.real_remote !== undefined || source.phone !== undefined)) source = "auto";
                ports[kind][i] = source;
            }
        }
    } else if (Array.isArray(slots)) {
        for (let i = 0; i < PORTS; i++) {
            const name = typeof slots[i] === "string" ? slots[i].trim() : "";
            if (name) ports.remote[i] = ports.gamecube[i] = { gamepad: name, nth: 0 };
        }
    }
    for (const kind of ["remote", "gamecube"]) {
        for (let i = 0; i < PORTS; i++) {
            if (!isDevice(ports[kind][i])) continue;
            for (let later = i + 1; later < PORTS; later++) {
                if (sameSource(ports[kind][later], ports[kind][i])) ports[kind][later] = "auto";
            }
        }
    }
    return ports;
}

export function findGamepad(gamepads, name, nth) {
    let seen = 0;
    const wanted = name.toLowerCase();
    for (let index = 0; index < gamepads.length; index++) {
        const pad = gamepads[index];
        if (!pad) continue;
        if (pad.name.toLowerCase() === wanted || (pad.guid ?? "").toLowerCase() === wanted) {
            if (seen === nth) return index;
            seen++;
        }
    }
    return undefined;
}

// An explicit DSU source's route: its slot, or its server's only enabled one (ports.rs).
function dsuRoute(routes, [server, slot]) {
    const enabled = routes.filter(route => route.server === server && route.target);
    return enabled.find(route => route.slot === slot) ?? (enabled.length === 1 ? enabled[0] : undefined);
}

export function resolvePorts(ports, live) {
    const gamepads = live.gamepads ?? [];
    const realRemotes = live.real_remotes ?? [];
    const phones = live.phones ?? [];
    const routes = live.dsu ?? [];
    const result = {};
    for (const kind of ["remote", "gamecube"]) {
        const letter = kind === "remote" ? "r" : "g";
        // "a1" is a phone playing player 1 on both consoles.
        const plays = route => !!route.target && (route.target[0] === letter || route.target[0] === "a");
        const feeds = Array.from({ length: PORTS }, () => ({ main: null, keyboard: false, phone: null }));
        const auto = index => ports[kind][index] === "auto";
        const claimedPads = new Set(), claimedReal = new Set(), claimedPhone = new Set(), claimedDsu = new Set();
        let keyboardClaimed = false;
        for (let index = 0; index < PORTS; index++) {
            const source = ports[kind][index];
            const feed = feeds[index];
            if (source === "keyboard") {
                keyboardClaimed = true;
                feed.keyboard = !!live.keyboard;
            } else if (source.gamepad !== undefined) {
                const position = findGamepad(gamepads, source.gamepad, source.nth);
                if (position !== undefined) {
                    claimedPads.add(position);
                    feed.main = `pad${position}`;
                }
            } else if (source.dsu) {
                const route = dsuRoute(routes, source.dsu);
                if (route) claimedDsu.add(`${route.server}.${route.slot}`);
                if (route?.live && plays(route)) feed.main = `dsu${route.server}.${route.slot}`;
            } else if (source.real_remote !== undefined) {
                claimedReal.add(source.real_remote);
                if (kind === "remote" && realRemotes[source.real_remote]) feed.main = `real${source.real_remote}`;
            } else if (source.phone !== undefined) {
                claimedPhone.add(source.phone);
                if (kind === "remote" && phones[source.phone]) feed.phone = source.phone;
            }
        }
        const pair = (candidates, mine) => {
            const paired = Array(PORTS).fill(undefined);
            const left = [];
            for (const n of candidates) {
                if (n < PORTS && auto(n) && paired[n] === undefined) paired[n] = n;
                else left.push(n);
            }
            for (const n of left) {
                const index = [0, 1, 2, 3].find(i => auto(i) && paired[i] === undefined);
                if (index !== undefined) paired[index] = n;
            }
            return paired.map(n => n === undefined ? null : mine(n));
        };
        const pads = pair(gamepads.flatMap((pad, n) => pad && !claimedPads.has(n) ? [n] : []), n => `pad${n}`);
        const real = kind === "remote"
            ? pair([0, 1, 2, 3].filter(n => realRemotes[n] && !claimedReal.has(n)), n => `real${n}`)
            : Array(PORTS).fill(null);
        for (let index = 0; index < PORTS; index++) {
            if (!auto(index)) continue;
            const route = routes.find(route => route.live && plays(route) && route.target.slice(1) === `${index + 1}`
                && !claimedDsu.has(`${route.server}.${route.slot}`));
            const feed = feeds[index];
            feed.main = real[index] ?? (route ? `dsu${route.server}.${route.slot}` : null) ?? pads[index];
            feed.keyboard = index === 0 && !!live.keyboard && !keyboardClaimed;
            if (kind === "remote" && phones[index] && !claimedPhone.has(index)) feed.phone = index;
        }
        result[kind] = feeds;
    }
    return result;
}
