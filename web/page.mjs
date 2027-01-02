import { softwarePresenter } from "./picture-filter.mjs";
import { combineDisplayEdits, displayIdentity, readGlobalDisplay, resolveDisplay, showDisplayForm } from "./display-settings.mjs";
import { EXTENSION_REQUEST, mapGameCube, mapRemote, remoteExtension, stickByte } from "./dsu-host.mjs";
import { probeDisc } from "./disc-range.mjs";
import { titleDisc } from "./library.mjs";
import { maxSlotBytes } from "./storage-format.mjs";
import { mountShell } from "./shell.mjs";
import { remoteCursor } from "./pointer.mjs";
import { REST, RemoteMotion, WheelTurn } from "./motion.mjs";
import { phoneHost } from "./phone-host.mjs";
import { playTogether, togetherWish } from "./together.mjs";
import { GAMECUBE, GAMECUBE_BUTTONS, menuButtons, MOTION, NUNCHUK, POINTER } from "./phone-link.mjs";
import { allocateGraphicsRing, graphicsRing } from "./graphics-ring.mjs";
import {
    REMOTE, driveRumble, isStandard, learner, padMapping, padSamples, padSources, readPorts, readSource,
    remoteSample, reportButtons, resolvePorts,
} from "./gamepads.mjs";
import {
    HID_CONNECTED, HID_DISCONNECTED, HID_REPORT, allocateHidRing, hidRing, parsePacket,
} from "./hid-ring.mjs";
import {
    AUDIO_MUTE, AUDIO_VOLUME, AUDIO_WORDS, CONTROL_WORDS, INPUT_BYTES,
    INPUT_ENTRY_BYTES, INPUT_SEQUENCE, LEFT, PAUSED, PERIOD_US, REAL_REMOTES, REAL_REMOTE_WORDS, REFRESH_US, RUMBLE, checkFeatures, configuredMode, exactOptions, progressiveScan,
    pageWorkers, refreshTrack, remoteExtensions, setProgressiveScan, startStep, wake,
} from "./shared.mjs";

const buttons = ["a", "b", "x", "y", "start", "left", "right", "down", "up", "z", "r", "l"];
const movement = ["stick_left", "stick_right", "stick_down", "stick_up", "c_left", "c_right", "c_down", "c_up"];
const axes = ["stick_x", "stick_y", "c_x", "c_y", "left_trigger", "right_trigger", "analog_a", "analog_b"];
const keys = [
    "z", "x", "c", "v", "return", "left", "right", "down", "up", "g", "e", "w",
    "a", "d", "s", "f", "j", "l", "k", "i",
];
const initialPad = [...padSources.slice(0, 16), "left_trigger", "right_trigger", "a", "b"];
// Motion keys and page hotkeys (spec 06 section 7), bindable like buttons.
const initialMotion = {
    shake: "tab", tilt_left: "comma", tilt_right: "period", swing: "space", swing_nunchuk: "shift",
    extension: "n", fullscreen: "o", recenter_dsu_pointer: "F8",
};
const calibrationAction = { start: 0, sample: 1, target: 2, retry: 3, save: 4, cancel: 5, reset: 6, auto: 7, use: 8, clear: 9, mark: 10, "sample-mark": 11, "cancel-mark": 12, undo: 13 };

export class ButtonGate {
    masks = new Map();
    held = new Set();
    physical = new Set();
    pressed = false;

    constructor(blocked) {
        this.blocked = blocked;
    }

    read(source, down) {
        this.track(source, down);
        if (!down) this.held.delete(source);
        else if (this.blocked()) this.held.add(source);
        return down && !this.held.has(source);
    }

    readMask(source, down) {
        const previous = this.masks.get(source);
        this.pressed ||= !!(down & ~(previous?.down ?? 0));
        const held = down & (this.blocked() ? down : previous?.held ?? 0);
        if (down) this.masks.set(source, { down, held });
        else this.masks.delete(source);
        return down & ~held;
    }

    track(source, down) {
        if (down) {
            this.pressed ||= !this.physical.has(source);
            this.physical.add(source);
        } else {
            this.physical.delete(source);
        }
    }
}

const remoteBits = [8, 4, 2, 1, 0x1000, 0x100, 0x200, 0x400, 0x800, 0x80, 0, 0x10];

function physicalKey(name) {
    const special = {
        return: "Enter", space: "Space", left: "ArrowLeft", right: "ArrowRight",
        up: "ArrowUp", down: "ArrowDown", shift: "ShiftLeft", shift_left: "ShiftLeft", shift_right: "ShiftRight", tab: "Tab", ",": "Comma", comma: "Comma",
        ".": "Period", period: "Period",
        escape: "Escape", backspace: "Backspace", control: "ControlLeft", option: "AltLeft",
    };
    const lower = name.toLowerCase();
    if (/^[a-z]$/.test(lower)) return "Key" + lower.toUpperCase();
    if (/^\d$/.test(lower)) return "Digit" + lower;
    if (/^f([1-9]|1\d|2[0-4])$/.test(lower)) return lower.toUpperCase();
    return special[lower] ?? name;
}

// The controller settings saved on the Rune home's Controls pages (the configuration file's
// keys), under the title's own settings.
export function withControls(settings, saved) {
    if (saved === undefined) {
        try { saved = JSON.parse(localStorage.getItem("rewiind-controls") ?? "{}"); } catch { /* none */ }
    }
    if (!saved || typeof saved !== "object" || Array.isArray(saved)) return settings;
    return {
        ...saved, ...settings,
        keyboard: { ...saved.keyboard, ...settings.keyboard },
        controller: { ...saved.controller, ...settings.controller },
    };
}

export function mapping(settings) {
    const keyMap = keys.map(physicalKey);
    const padMap = [...initialPad];
    const motionKeys = Object.fromEntries(Object.entries(initialMotion).map(([dest, key]) => [dest, physicalKey(key)]));
    let padShake = "left_stick";
    for (const [dest, source] of Object.entries(settings.keyboard ?? {})) {
        const index = [...buttons, ...movement].indexOf(dest);
        if ((index < 0 && !(dest in motionKeys)) || typeof source !== "string") throw new Error(`Unknown keyboard binding ${dest}`);
        if (index < 0) motionKeys[dest] = physicalKey(source);
        else keyMap[index] = physicalKey(source);
    }
    for (const [dest, source] of Object.entries(settings.controller ?? {})) {
        const index = [...buttons, ...axes].indexOf(dest);
        if ((index < 0 && dest !== "shake") || !padSources.includes(source)) throw new Error(`Unknown controller binding ${dest}`);
        if (index < 0) padShake = source;
        else padMap[index] = source;
    }
    // A key bound to a button keeps that meaning.
    for (const dest of Object.keys(motionKeys)) if (keyMap.includes(motionKeys[dest])) motionKeys[dest] = undefined;
    const strength = Number(settings.swing_strength ?? 1);
    if (!(strength >= 0.5 && strength <= 2)) throw new Error("swing_strength must be between 0.5 and 2.");
    return { keyMap, padMap, motionKeys, padShake, swingStrength: strength };
}

// The extension setting a phone's layout asks for (spec 06b section 1): a Nunchuk for Remote +
// Nunchuk, none for Wii Remote and Sideways, and no change for GameCube.
export function phoneExtension(phone) {
    if (!phone || phone.unknown || phone.flags & GAMECUBE) return;
    return phone.flags & NUNCHUK ? "nunchuk" : "none";
}

// Adds a phone remote's state (spec 06b section 3) to one slot's controller and Wii Remote
// entries. Buttons combine with the other sources and the stick pushed further wins. The phone's
// pointer replaces the mouse's; its acceleration replaces gravity, and the page's own motion
// (keys, mouse swing, gamepad stick) still adds on top.
function addPhone(scratch, view, gc, remote, phone, pageAcceleration, remoteButtons, nunchukButtons, nunchukAllowed) {
    const further = (current, value) => Math.abs(value - 128) > Math.abs(current - 128) ? value : current;
    const mask = scratch[gc + 1] | (scratch[gc + 2] << 8) | phone.gamecube;
    scratch[gc + 1] = mask;
    scratch[gc + 2] = mask >> 8;
    scratch[gc + 3] = further(scratch[gc + 3], phone.stick[0]);
    scratch[gc + 4] = further(scratch[gc + 4], phone.stick[1]);
    scratch[gc + 5] = further(scratch[gc + 5], phone.cStick[0]);
    scratch[gc + 6] = further(scratch[gc + 6], phone.cStick[1]);
    scratch[gc + 7] = Math.max(scratch[gc + 7], phone.triggers[0]);
    scratch[gc + 8] = Math.max(scratch[gc + 8], phone.triggers[1]);
    if (phone.gamecube & GAMECUBE_BUTTONS.a) scratch[gc + 9] = 255;
    if (phone.gamecube & GAMECUBE_BUTTONS.b) scratch[gc + 10] = 255;
    const buttons = scratch[remote + 1] | (scratch[remote + 2] << 8) | remoteButtons;
    scratch[remote + 1] = buttons;
    scratch[remote + 2] = buttons >> 8;
    if (phone.flags & POINTER) {
        scratch[remote + 3] = 1;
        view.setFloat32(remote + 5, phone.pointer[0], true);
        view.setFloat32(remote + 9, phone.pointer[1], true);
    }
    if (nunchukAllowed && phone.flags & NUNCHUK) {
        scratch[remote + 13] = further(scratch[remote + 13], phone.nunchuk[0]);
        scratch[remote + 14] = further(scratch[remote + 14], phone.nunchuk[1]);
        scratch[remote + 15] |= nunchukButtons;
    }
    if (phone.flags & MOTION) {
        for (let axis = 0; axis < 3; axis++) {
            const value = phone.acceleration[axis] + pageAcceleration[axis] - REST[axis];
            view.setFloat32(remote + 25 + 4 * axis, value, true);
        }
    }
}

// Writes one controller entry and one Wii Remote entry per slot into the shared input block
// (spec 06 sections 2 and 7.1, spec 09 section 4). Slot 1 also takes the keyboard and the mouse;
// a phone remote (spec 06b) adds to its player's slot.
export function pressedControls(pads, learned, held, point, pointerButtons, { keyMap, padMap, motionKeys, padShake }, input, scratch, control, gate, motion) {
    scratch.fill(0);
    const coordinates = new DataView(scratch.buffer, scratch.byteOffset, scratch.byteLength);
    for (let slot = 0; slot < 4; slot++) {
        const pad = pads[slot];
        const phone = motion.phones[slot];
        const dsuRemote = motion.dsu.remote[slot];
        const dsuGameCube = motion.dsu.gamecube[slot];
        const extension = motion.extensions[slot];
        const mappedRemote = dsuRemote && mapRemote(dsuRemote.report, extension, dsuRemote.config);
        const mappedPad = dsuGameCube && mapGameCube(dsuGameCube.report);
        // The keyboard plays the player the port settings give it (spec 06d), player 1 by default.
        const keyboard = slot === (motion.keyboardSlot ?? 0);
        const external = (source, mask) => keyboard ? gate.readMask(source, mask ?? 0) : mask ?? 0;
        // HOME belongs to the site's menu even when it uses the HTML fallback.
        const home = motion.shellHome ? ~REMOTE.home : ~0;
        const phoneRemote = external("phone:remote", phone && phone.remote & home);
        const phoneNunchuk = external("phone:nunchuk", phone?.nunchukButtons);
        const dsuButtons = external("dsu:remote", mappedRemote && mappedRemote.buttons & home);
        const dsuNunchuk = external("dsu:nunchuk", mappedRemote?.nunchukButtons);
        const dsuClassic = external("dsu:classic", mappedRemote?.classicButtons);
        if (!keyboard && !pad && !phone && !dsuRemote && !dsuGameCube) continue;
        const map = padMapping(pad, learned);
        const key = index => +(keyboard && held.has(keyMap[index]));
        const keyAxis = index => key(13 + 2 * index) - key(12 + 2 * index);
        const source = name => readSource(pad, map, name);
        const value = (index, replaced) => replaced ? 0 : source(padMap[index]);
        const axis = (index, mapped) => mapped
            ? keyAxis(index) || mapped.sticks[index] || 0
            : Math.max(-1, Math.min(1, value(12 + index) + keyAxis(index)));
        const entryAxis = (index, mapped) => Math.round(128 + 127 * axis(index, mapped));
        const remoteKey = code => keyboard && gate.read("key:" + code, held.has(code));
        const remotePad = name => {
            const down = source(name) > 0.5;
            const pressed = keyboard ? gate.read("pad:" + name, down) : down;
            return !dsuRemote && pressed;
        };
        const remoteButton = (code, name) => {
            const fromKey = remoteKey(code);
            const fromPad = remotePad(name);
            return fromKey || fromPad;
        };
        const analog = (index, button, mappedValue) =>
            Math.max(255 * key(button), mappedValue ?? Math.round(255 * Math.max(value(index), 0)));

        let mask = mappedPad?.buttons ?? 0;
        let remoteMask = dsuButtons;
        let localExtensionMask = 0;
        for (let i = 0; i < buttons.length; i++) {
            if (key(i) || value(i, mappedPad) > 0.5) mask |= 1 << i;
            if (remoteButton(keyMap[i], padMap[i])) {
                if (!dsuRemote || extension !== "classic") remoteMask |= remoteBits[i];
                localExtensionMask |= 1 << i;
            }
        }
        // While a swing key is held, the mouse pointer stays where it was (spec 06 §7.2).
        const swinging = keyboard && !!motion.swing;
        const pointing = keyboard ? (swinging ? motion.swing.point : point) : undefined;
        if (keyboard) {
            for (const code of keyMap.slice(12)) gate.track("axis-key:" + code, held.has(code));
            for (const name of padMap.slice(12)) gate.track("axis-pad:" + name, Math.abs(source(name)) > 0.5);
            const primary = gate.read("mouse:primary", !!(pointerButtons & 1));
            const secondary = gate.read("mouse:secondary", !!(pointerButtons & 2));
            if ((pointing || swinging) && primary) remoteMask |= 8;
            if ((pointing || swinging) && secondary) remoteMask |= 4;
            if (mappedRemote) {
                const moved = mappedRemote.sticks.some(value => Math.abs(value) > 0.5)
                    || mappedRemote.triggers.some(value => value > 127);
                gate.track("dsu:axes", moved);
            } else {
                gate.track("dsu:axes", false);
            }
        }
        const nunchuk = extension === "nunchuk";
        const motionKey = name => keyboard && !!motionKeys[name] && held.has(motionKeys[name]);
        const acceleration = motion.remotes[slot].update(motion.now, {
            shake: motionKey("shake") || (!dsuRemote && source(padShake) > 0.5),
            tiltLeft: motionKey("tilt_left"),
            tiltRight: motionKey("tilt_right"),
            remoteTarget: swinging ? motion.swing.remote : undefined,
            nunchukTarget: swinging && nunchuk ? motion.swing.nunchuk : undefined,
            turn: swinging ? motion.swing.turn : undefined,
            stick: pad && !dsuRemote ? [source("right_x"), source("right_y")] : undefined,
        });
        const gc = slot * INPUT_ENTRY_BYTES;
        scratch[gc] = Number(keyboard || !!(pad || phone || dsuGameCube));
        scratch[gc + 1] = mask;
        scratch[gc + 2] = mask >> 8;
        for (let i = 0; i < 4; i++) {
            scratch[gc + 3 + i] = mappedPad && !keyAxis(i) ? stickByte(mappedPad.sticks[i]) : entryAxis(i, mappedPad);
        }
        scratch[gc + 7] = analog(16, 11, mappedPad?.triggers[0]);
        scratch[gc + 8] = analog(17, 10, mappedPad?.triggers[1]);
        scratch[gc + 9] = analog(18, 0, mappedPad?.analog[0]);
        scratch[gc + 10] = analog(19, 1, mappedPad?.analog[1]);

        const remote = (4 + slot) * INPUT_ENTRY_BYTES;
        scratch[remote] = Number(keyboard || !!(pad || phone || dsuRemote));
        scratch[remote + 1] = remoteMask;
        scratch[remote + 2] = remoteMask >> 8;
        scratch[remote + 3] = Number(!!pointing);
        if (pointing) {
            coordinates.setFloat32(remote + 5, pointing[0], true);
            coordinates.setFloat32(remote + 9, pointing[1], true);
        }
        scratch[remote + 13] = entryAxis(0, mappedRemote);
        scratch[remote + 14] = entryAxis(1, mappedRemote);
        // Page bindings put R on Z and L on C; DSU uses L2 and L1.
        scratch[remote + 15] = dsuNunchuk | ((localExtensionMask >> 10) & 3);
        scratch[remote + 16] = entryAxis(2, mappedRemote);
        scratch[remote + 17] = entryAxis(3, mappedRemote);
        scratch[remote + 18] = analog(16, 11, mappedRemote && (mappedRemote.triggers[0] ?? 0));
        scratch[remote + 19] = analog(17, 10, mappedRemote && (mappedRemote.triggers[1] ?? 0));
        const extensionMask = localExtensionMask | dsuClassic;
        scratch[remote + 20] = extensionMask;
        scratch[remote + 21] = extensionMask >> 8;
        scratch[remote + 22] = Number(remoteButton("KeyT", "left_shoulder"))
            | (Number(remoteButton("KeyH", "options")) << 1)
            | (Number(remoteButton("KeyB", "home")) << 2);
        scratch[remote + 23] = Number(keyboard && held.has("KeyR"));
        scratch[remote + 24] = 3;
        for (let axis = 0; axis < 3; axis++) {
            coordinates.setFloat32(remote + 25 + 4 * axis, acceleration.remote[axis], true);
            coordinates.setFloat32(remote + 41 + 4 * axis, acceleration.nunchuk[axis], true);
        }
        scratch[remote + 37] = EXTENSION_REQUEST[extension];
        coordinates.setInt16(remote + 38, Math.round(1000 * acceleration.reach), true);
        // A sender that feels for itself how the Remote lies has the last word.
        coordinates.setInt8(remote + 40, mappedRemote?.acceleration ? 0 : acceleration.roll);
        if (phone) addPhone(scratch, coordinates, gc, remote, phone, acceleration.remote,
            phoneRemote, phoneNunchuk, !dsuRemote || nunchuk);
        if (mappedRemote?.acceleration) {
            mappedRemote.acceleration.forEach((value, axis) => coordinates.setFloat32(remote + 25 + 4 * axis, value, true));
        }
        if (dsuRemote && dsuRemote.config.pointer !== "off") {
            const target = dsuRemote.point;
            scratch[remote + 3] = Number(!!target);
            coordinates.setFloat32(remote + 5, target?.[0] ?? 0, true);
            coordinates.setFloat32(remote + 9, target?.[1] ?? 0, true);
        }
    }

    let changed = false;
    for (let i = 0; i < scratch.length; i++) changed ||= Atomics.load(input, i) !== scratch[i];
    if (changed) {
        Atomics.add(control, INPUT_SEQUENCE, 1);
        for (let i = 0; i < scratch.length; i++) Atomics.store(input, i, scratch[i]);
        Atomics.add(control, INPUT_SEQUENCE, 1);
        wake(control);
    }
}

const learnedKey = "rewiind-pad-mappings";

function loadLearned() {
    try {
        const value = JSON.parse(localStorage.getItem(learnedKey) ?? "{}");
        return value && typeof value === "object" && !Array.isArray(value) ? value : {};
    } catch {
        return {};
    }
}

function saveLearned(learned) {
    try {
        localStorage.setItem(learnedKey, JSON.stringify(learned));
    } catch {
        // The mapping lasts until the page closes.
    }
}

function download(name, data) {
    const url = URL.createObjectURL(new Blob([data]));
    const link = document.createElement("a");
    link.href = url;
    link.download = name;
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

async function remembered(scope, value) {
    return new Promise(resolve => {
        const open = indexedDB.open("rewiind-disc-handles", 1);
        open.onupgradeneeded = () => open.result.createObjectStore("discs");
        open.onerror = () => resolve();
        open.onsuccess = () => {
            const db = open.result;
            try {
                const store = db.transaction("discs", value ? "readwrite" : "readonly").objectStore("discs");
                const req = value ? store.put(value, scope) : store.get(scope);
                req.onsuccess = () => resolve(req.result);
                req.onerror = () => resolve();
            } catch {
                resolve();
            } finally {
                db.close();
            }
        };
    });
}

// Embedded in the site's home page (`?embed=1`, the seamless flow): the home page owns the
// window, full screen and the menu; this page plays one title full window and reports back.
const embedded = typeof window !== "undefined" && window.parent !== window
    && new URLSearchParams(location.search).has("embed");
const toParent = message => {
    if (embedded) window.parent.postMessage({ rewiind: true, ...message }, location.origin);
};
if (embedded) document.documentElement.dataset.embed = "";

async function main() {
    const ui = Object.fromEntries([...document.querySelectorAll("[id]")].map(node => [node.id, node]));
    const say = message => {
        ui.status.textContent = message;
        toParent({ type: "status", message });
    };
    // The library shows only the picture, so a notice is over it there, for a while.
    let noticeTimer;
    if (embedded) ui.display.append(ui.notice);
    const warn = (message, more = false) => {
        ui.notice.textContent = more && !ui.notice.hidden ? `${ui.notice.textContent} ${message}`.trim() : message;
        if (!embedded) return;
        ui.notice.hidden = false;
        clearTimeout(noticeTimer);
        noticeTimer = setTimeout(() => { ui.notice.hidden = true; }, 15_000);
    };
    checkFeatures();
    const response = await fetch("./build.json");
    if (!response.ok) throw new Error("Build manifest unavailable.");
    const build = await response.json();
    ui.id.textContent = build.id;
    let phoneInput = () => {};
    // By the name on its banner, which the main screen keeps under the title's key.
    let gameName;
    try { gameName = JSON.parse(localStorage.getItem("rewiind-banner:" + location.pathname.split("/").at(-2)))?.name; } catch { /* its number */ }
    const phones = phoneHost({
        menu: embedded ? ui["game-menu"] : undefined,
        game: {
            console: String(build.console).toLowerCase() === "gamecube" ? "gamecube" : "wii",
            title: gameName ?? build.title ?? build.id,
        },
        changed: () => phoneInput(),
    });
    const { dsu } = phones;
    phones.start();
    // And the next press brings the sound, also after a call or another app took it.
    for (const type of ["pointerup", "keydown"]) {
        document.addEventListener(type, () => { if (context && context.state !== "running") context.resume().catch(() => {}); }, { capture: true, passive: true });
    }
    ui.home.hidden = !build.site;
    const mode = ui["play-mode"];
    mode.querySelector('[value="exact"]').disabled = !!build.fastFloat;
    mode.querySelector('[value="play"]').disabled = !build.playStart && !build.playModule && !build.play;
    if (build.channel) {
        ui.media.textContent = "Channel WAD";
        ui.directory.parentElement.hidden = true;
        ui.choose.textContent = "Remember WAD";
    }
    let autoStart = !!build.site && new URLSearchParams(location.search).has("play");
    const launched = new URLSearchParams(location.search).has("launched");
    // A tile launch (spec 06e section 5): `resume` carries on from the resume state, `fresh`
    // starts over, `earlier` carries on from the newest kept place; all keep a resume state when
    // the player leaves.
    const earlierLaunch = new URLSearchParams(location.search).has("earlier");
    const resumeLaunch = earlierLaunch || new URLSearchParams(location.search).has("resume");
    const freshLaunch = new URLSearchParams(location.search).has("fresh");
    // When each save-state slot was saved, once the worker reports them.
    let stateSlots = null, statePictures = [], stateReports = 0;
    const handleKey = build.handle ?? build.scope;
    const store = (prefix, value) => {
        if (!build.site) return;
        try { localStorage.setItem(prefix + handleKey, value); } catch { /* optional display metadata */ }
    };

    const control = new Int32Array(new SharedArrayBuffer(CONTROL_WORDS * 4));
    const input = new Uint8Array(new SharedArrayBuffer(INPUT_BYTES));
    const audio = new Int32Array(new SharedArrayBuffer(AUDIO_WORDS * 4));
    const hidInBuffer = allocateHidRing();
    const hidOutBuffer = allocateHidRing();
    Atomics.store(control, AUDIO_VOLUME, 1000);
    // Volume and mute from the Rune home's Sound page (slice 6), when it saved them.
    try {
        const sound = JSON.parse(localStorage.getItem("rewiind-sound") ?? "null");
        if (sound && Number.isFinite(sound.volume)) {
            ui.volume.value = String(Math.round(Math.min(Math.max(sound.volume, 0), 1) * 1000));
            Atomics.store(control, AUDIO_VOLUME, Number(ui.volume.value));
        }
        if (sound && typeof sound.mute === "boolean") {
            ui.mute.checked = sound.mute;
            Atomics.store(control, AUDIO_MUTE, Number(sound.mute));
        }
    } catch { /* the page's own defaults */ }
    const worker = new Worker("./machine-worker.mjs", { type: "module" });
    const wish = togetherWish();
    const together = wish && playTogether({
        wish, game: build.id, hasCard: build.console === "GameCube", mount: ui.display, control, tell: message => worker.postMessage(message), leave: () => goHome(true),
    });
    const paint = softwarePresenter(ui.screen);
    const captures = new Map();
    let selected, served, directory, bindings = mapping({}), ready = false, running = false, hasRun = false;
    let extensions = remoteExtensions({}), replaying = false, toastTimer, playClock;
    // The layout each phone last asked for, per player slot (spec 06b section 1), so a change on
    // the page sticks until the phone's layout changes again.
    const phoneLayouts = [undefined, undefined, undefined, undefined];
    const dsuExtensions = [undefined, undefined, undefined, undefined];
    const pageExtensionChanged = new Set();
    let runUsesDsu = false;
    // A short notice over the picture, shown in full screen too.
    const toast = message => {
        ui.toast.textContent = message;
        ui.toast.hidden = false;
        clearTimeout(toastTimer);
        toastTimer = setTimeout(() => { ui.toast.hidden = true; }, 2500);
    };
    const savePageSettings = changes => worker.postMessage({ type: "page-settings", changes });
    // Spec 06 section 7.3: the change reaches the guest through the entry's request at the next
    // field and is saved with the disc's settings.
    function toggleExtension(slot) {
        setExtension(slot, extensions[slot] === "nunchuk" ? "none" : "nunchuk");
    }
    function setExtension(slot, kind, { resample = true, announce = true } = {}) {
        if (replaying || extensions[slot] === kind) return;
        extensions[slot] = kind;
        pageExtensionChanged.add(slot);
        if (resample) sample();
        if (announce) toast(`Remote ${slot + 1}: Nunchuk ${kind === "nunchuk" ? "plugged in" : "unplugged"}`);
        savePageSettings({ remote_extensions: Object.fromEntries(extensions.map((kind, slot) => [slot + 1, kind])) });
        showExtensions();
        if (!ui["game-menu"].hidden) renderMenu();
    }
    const presentRemotes = () => {
        const phoneSlots = phones.slots();
        const dsuRemotes = dsu.targets(performance.now()).assigned;
        const pads = slotPads();
        return [0, 1, 2, 3].filter(slot => slot === 0 || pads[slot] || phoneSlots[slot] || dsuRemotes[slot]);
    };
    const extensionButton = slot => {
        const button = document.createElement("button");
        button.textContent = `Remote ${slot + 1}: ${extensions[slot] === "nunchuk" ? "Nunchuk" : "No extension"}`;
        button.disabled = replaying;
        button.onclick = () => toggleExtension(slot);
        return button;
    };
    function showExtensions() {
        ui.extensions.replaceChildren(...(build.console === "GameCube" ? [] : presentRemotes().map(extensionButton)));
    }

    // Play view (spec 06 section 7.4).
    const toggleFullscreen = () => {
        if (embedded) {
            toParent({ type: "fullscreen" });
            return;
        }
        if (document.fullscreenElement) document.exitFullscreen().catch(error => warn(error.message));
        else ui.display.requestFullscreen().catch(error => warn(error.message));
    };
    ui.fullscreen.onclick = toggleFullscreen;
    let idleTimer;
    const idleCursor = () => {
        ui.display.classList.remove("idle");
        clearTimeout(idleTimer);
        if (document.fullscreenElement) idleTimer = setTimeout(() => ui.display.classList.add("idle"), 2000);
    };
    ui.display.addEventListener("pointermove", idleCursor);
    document.addEventListener("fullscreenchange", () => {
        idleCursor();
        if (document.fullscreenElement && running && !menuOpen()) activeScreen().focus({ preventScroll: true });
    });
    let wakeWanted = false, wakeLock, wakeRequest, wakeLogged = false;
    function holdWake(wanted) {
        wakeWanted = wanted;
        updateWake();
    }
    async function updateWake() {
        if (wakeRequest) return;
        if (!wakeWanted || document.visibilityState !== "visible") {
            const lock = wakeLock;
            wakeLock = undefined;
            await lock?.release().catch(() => {});
            return;
        }
        if (wakeLock || !navigator.wakeLock) return;
        try {
            wakeRequest = navigator.wakeLock.request("screen");
            wakeLock = await wakeRequest;
            wakeLock.addEventListener("release", () => { wakeLock = undefined; });
        } catch (error) {
            if (!wakeLogged) console.warn(`Screen wake lock unavailable: ${error.message}`);
            wakeLogged = true;
        } finally {
            wakeRequest = undefined;
        }
        if (!wakeWanted) updateWake();
    }
    document.addEventListener("visibilitychange", updateWake);
    let persisted = false, temporary = false;
    const showPersistence = persistent => {
        persisted = !!persistent;
        if (temporary) {
            ui.persistence.textContent = ui.export.disabled ? "Saves last only in this tab."
                : "Saves last only in this tab. Export storage before you close it.";
        } else {
            ui.persistence.textContent = persistent ? "Storage is persistent."
                : "Your browser may clear saves when it runs short of space. Export storage to keep a copy.";
        }
    };
    navigator.storage?.persisted?.().then(showPersistence).catch(() => {});
    let persistenceAsked = false;
    function askPersistence() {
        if (persistenceAsked || !navigator.storage?.persisted) return;
        persistenceAsked = true;
        navigator.storage.persisted()
            .then(persistent => persistent || navigator.storage.persist())
            .then(showPersistence)
            .catch(() => {});
    }
    ui["swing-strength"].oninput = () => {
        bindings.swingStrength = ui["swing-strength-value"].value = Number(ui["swing-strength"].value);
    };
    ui["swing-strength"].onchange = () => savePageSettings({ swing_strength: bindings.swingStrength });
    let nextMode;
    let calibration = { stage: "closed" }, calibrationPending = false;
    let menuItems = [];
    // The note of a saved fit leaves the game its input.
    const calibrating = () => calibrationPending || !["closed", "saved"].includes(calibration.stage);
    const observing = stage => stage === "probing" || stage === "marking";
    const marking = () => calibration.stage === "marking" || calibration.stage === "mark_ready";
    const sampling = () => calibration.stage === "first" || calibration.stage === "second";
    const gate = new ButtonGate(calibrating);
    // Which source plays each port (spec 06d), from the controls' `controller_ports`.
    let savedPorts = readPorts();
    let compiling, firstFrame, graphicsCompile, started;
    let gpuActive = false, graphicsCapability, graphicsWorker, pointerFrameToken = 0;
    let displaySettings = {}, displayResult, nativePictureSize, shownPicture;
    let globalDisplay = {};
    readGlobalDisplay().then(value => { globalDisplay = value ?? {}; })
        .catch(error => warn(error.message));
    // The game as it was saved, without the menu, which has a canvas of its own.
    async function statePicture(slot, time) {
        try {
            const canvas = activeScreen();
            const wide = canvas.dataset.wide === "true";
            const picture = new OffscreenCanvas(320, wide ? 180 : 240);
            const context = picture.getContext("2d", { alpha: false });
            context.imageSmoothingQuality = "high";
            context.drawImage(canvas, 0, 0, picture.width, picture.height);
            const bytes = new Uint8Array(await (await picture.convertToBlob({ type: "image/png" })).arrayBuffer());
            worker.postMessage({ type: "state-picture", slot, time, bytes }, [bytes.buffer]);
        } catch (error) {
            console.warn("state picture", error);
        }
    }
    const activeScreen = () => gpuActive ? ui["gpu-screen"] : ui.screen;
    // The Rune shell (slice 6): its HOME screen replaces the page's menu on a site with the
    // bundle; `?shell=0` and single-title builds keep the game-only page.
    let shell, early;
    // A line for the player, over the game. The shell may still be loading.
    const tell = message => {
        if (shell) return shell.status(message);
        early = message;
        warn(message);
    };
    const menuOpen = () => shell ? shell.isOpen() : !ui["game-menu"].hidden;
    // Real Remotes' core buttons by WebHID device number, and the latest controller input the
    // shell's pages read (`inputs`).
    const hidButtons = new Map();
    let lastInputs = { pads: [], remotes: [] }, remoteHomeHeld = false;
    const handCursor = remoteCursor();
    mountShell({
        site: !!build.site, display: ui.display, screen: activeScreen, calibrating,
        calls: shellCalls(),
        lost: open => {
            shell = undefined;
            delete ui.display.dataset.shell;
            if (open) showMenu(true);
        },
        commands: {
            pause: () => setPaused(true),
            resume: () => {
                setPaused(false);
                activeScreen().focus({ preventScroll: true });
            },
            reset: () => reset(),
            menu: () => goHome(),
            save: slot => worker.postMessage({ type: "state", op: "save", slot }),
            load: slot => worker.postMessage({ type: "state", op: "load", slot }),
            fresh: () => worker.postMessage({ type: "state", op: "fresh" }),
        },
    }).then(mounted => {
        shell = mounted;
        if (shell) ui.display.dataset.shell = "rune";
        if (shell && early) shell.status(early);
    }).catch(error => console.warn("Rune shell unavailable", error));
    function sizePicture(pixels) {
        const canvas = activeScreen();
        const bounds = canvas.getBoundingClientRect();
        const ratio = window.devicePixelRatio;
        const size = {
            width: pixels?.inlineSize ?? Math.round(bounds.width * ratio),
            height: pixels?.blockSize ?? Math.round(bounds.height * ratio),
        };
        if (!size.width || !size.height) return;
        if (gpuActive) graphicsWorker?.postMessage({ type: "picture-size", ...size });
        else paint.resize(size);
    }

    function pictureFilter(display) {
        if (gpuActive) graphicsWorker?.postMessage({ type: "picture-filter", display });
        else paint.options(display);
    }

    function selectRenderer(gpu) {
        gpuActive = gpu;
        ui.screen.hidden = gpu;
        ui["gpu-screen"].hidden = !gpu;
        ui.stats.dataset.renderer = gpu ? "gpu" : "software";
        sizePicture();
    }
    selectRenderer(false);

    const graphicsReady = (() => {
        if (!build.gpu || !navigator.gpu || !ui["gpu-screen"].transferControlToOffscreen) {
            warn(build.gpu
                ? "WebGPU worker canvas unavailable. Using the software renderer."
                : "WebGPU bindings unavailable in this build. Using the software renderer.");
            return Promise.resolve();
        }
        return new Promise(resolve => {
            const buffer = allocateGraphicsRing();
            const ring = graphicsRing(buffer);
            const channels = new MessageChannel();
            const graphics = new Worker("./graphics-worker.mjs", { type: "module" });
            graphicsWorker = graphics;
            const fail = message => {
                if (graphicsWorker !== graphics) return;
                graphicsWorker = undefined;
                clearTimeout(availability);
                graphicsCapability = undefined;
                ring.fail();
                graphics.terminate();
                worker.postMessage({ type: "graphics-failed", message });
                warn(`WebGPU unavailable. ${message} Software rendering is available on Start.`);
                resolve();
            };
            const availability = setTimeout(() => fail("The graphics worker did not initialize."), 20_000);
            graphics.onerror = event => fail(event.message || "The graphics worker failed");
            graphics.onmessage = ({ data }) => {
                if (data.type === "ready") {
                    clearTimeout(availability);
                    graphicsCapability = { maxTextureSize: data.maxTextureSize, samples: data.samples };
                    graphicsCompile = data;
                    worker.postMessage({
                        type: "graphics", buffer, port: channels.port2, notifyByPort: data.notifyByPort,
                    }, [channels.port2]);
                    resolve();
                } else if (data.type === "unavailable") {
                    fail(data.message);
                } else if (data.type === "pointer-frame") {
                    if (data.token === pointerFrameToken && gpuActive) {
                        worker.postMessage(data, [data.observation.buffer]);
                    }
                } else if (data.type === "drawn") {
                    drawn = true;
                    worker.postMessage({ type: "graphics-drawn" });
                } else if (data.type === "native-picture-size") {
                    nativePictureSize = data.size;
                } else if (data.type === "picture-shown") {
                    shownPicture = data.sizes;
                } else if (data.type === "memory") {
                    ui.stats.dataset.graphicsMemoryBytes = data.bytes;
                } else if (data.type === "first-field" || data.type === "field-aspect") {
                    ui["gpu-screen"].dataset.wide = String(data.wide);
                    sizePicture();
                    if (data.type === "first-field") {
                        worker.postMessage({ type: "graphics-presented" });
                        firstFrame = performance.now() - started;
                        startInfo();
                    }
                }
            };
            const canvas = ui["gpu-screen"].transferControlToOffscreen();
            graphics.postMessage({
                buffer, canvas, port: channels.port1, control: control.buffer, version: build.graphics, scope: build.scope,
            }, [canvas, channels.port1]);
        });
    })();
    let context, audioReady;
    let probing = autoStart && !build.channel;
    let probeFailed = false;
    const choose = (files, dir) => {
        if (!files.length) return;
        probing = false;
        served = undefined;
        selected = [...files].map(file => ({
            file,
            path: dir ? file.webkitRelativePath.split("/").slice(1).join("/") : "",
        }));
        directory = dir;
        ui.start.disabled = !ready;
        say(dir ? "Extracted disc selected." : embedded ? "Opening the disc…" : build.channel ? "Channel WAD selected." : "Disc image selected.");
        if (ready && autoStart) ui.start.click();
    };
    // The first pictures of many games are black. The page around this one keeps its line about the start over them.
    let picturing, drawn = false;
    const showPicture = () => {
        if (!embedded || picturing === started) return;
        const run = picturing = started, since = performance.now();
        const look = () => {
            if (run !== started) return;
            if (!gpuActive || drawn || shell?.isOpen() || performance.now() - since > 25_000) toParent({ type: "playing" });
            else setTimeout(look, 100);
        };
        toParent({ type: "status", message: "Waiting for the first picture…" });
        look();
    };
    let preparing = "";
    const startInfo = () => {
        if (!compiling) return;
        const bytes = compiling.cached ? "cached module" : `${compiling.transferBytes.toLocaleString()} bytes`;
        ui.startup.textContent = `Wasm ${bytes} · compile ${compiling.compileMs.toFixed(0)} ms`
            + (firstFrame ? ` · first field ${firstFrame.toFixed(0)} ms after Start` : "");
        ui.startup.dataset.compileMs = compiling.compileMs;
        ui.startup.dataset.transferBytes = compiling.transferBytes;
        if (firstFrame) {
            ui.startup.dataset.firstFrameMs = firstFrame;
            showPicture();
        }
        if (graphicsCompile && gpuActive) {
            ui.startup.textContent += ` · graphics ${graphicsCompile.transferBytes.toLocaleString()} bytes, ${graphicsCompile.compileMs.toFixed(0)} ms`;
            ui.startup.dataset.graphicsBytes = graphicsCompile.transferBytes;
            ui.startup.dataset.graphicsCompileMs = graphicsCompile.compileMs;
        }
    };
    const startTiming = () => {
        firstFrame = undefined;
        drawn = false;
        delete ui.startup.dataset.firstFrameMs;
        started = performance.now();
    };
    const names = { 2: "frames", 3: "audio", 4: "report" };
    const discWaiting = "The disc is slow to answer. Waiting for it…";
    let beforeWaiting = "";
    let wantReport = false;
    const helpers = pageWorkers(worker);
    worker.onmessage = ({ data }) => {
        switch (data.type) {
            case "packets":
                together.packets(data.packets);
                break;
            case "together":
                together.view(data.view);
                break;
            case "together-ended":
                running = false;
                holdWake(false);
                toParent({ type: "lobby" });
                together.ended(data);
                break;
            case "page-worker":
                helpers(data);
                break;
            case "served-disc-waiting":
                // The game stands still until the disc answers.
                if (data.slow) {
                    if (ui.status.textContent !== discWaiting) beforeWaiting = ui.status.textContent;
                    say(discWaiting);
                } else if (ui.status.textContent === discWaiting) {
                    say(beforeWaiting);
                }
                break;
            case "served-disc-error":
                served = undefined;
                data.message = `Served disc failed. ${data.message} Choose a disc to start again.`;
                // Apply the usual stopped-state controls.
            case "error":
                say(data.message);
                running = false;
                runUsesDsu = false;
                dsu.setSession(true, false);
                holdWake(false);
                if (nextMode) mode.value = nextMode;
                clearCalibration();
                ui.pause.disabled = true;
                ui.reset.disabled = ui.report.disabled = ui.record.disabled = true;
                ui.start.disabled = !(selected || served);
                ui.home.disabled = false;
                break;
            case "notice":
                warn(data.message, true);
                break;
            case "states":
                stateSlots = data.slots;
                statePictures = data.pictures;
                stateReports++;
                if (data.saved) statePicture(data.saved, data.slots[data.saved - 1]);
                shell?.refresh();
                if (data.status) tell(data.status);
                break;
            case "states-status":
                tell(data.status);
                break;
            case "display-edit-result":
                if (data.error) displayResult?.reject(new Error(data.error));
                else displayResult?.resolve();
                displayResult = undefined;
                break;
            case "display-settings":
                displaySettings = data.settings;
                ui.settings.value = JSON.stringify(data.settings, null, 2);
                break;
            case "settings":
                displaySettings = data.settings;
                ui["open-display-settings"].disabled = false;
                ready = true;
                const controls = withControls(data.settings);
                try { bindings = mapping(controls); } catch (error) { warn(error.message); }
                if (!replaying) {
                    extensions = remoteExtensions(data.settings);
                    phoneLayouts.fill(undefined);
                    dsuExtensions.fill(undefined);
                }
                ui["swing-strength"].value = ui["swing-strength-value"].value = bindings.swingStrength;
                showExtensions();
                savedPorts = readPorts(controls.controller_ports, controls.controller_slots);
                ui.settings.value = JSON.stringify(data.settings, null, 2);
                mode.disabled = false;
                nextMode = configuredMode(build, data.settings);
                mode.value = nextMode;
                if (running && nextMode === "exact") {
                    runUsesDsu = false;
                    dsu.setSession(false, false);
                    sample();
                } else if (!running && !hasRun) {
                    dsu.setSession(true, nextMode !== "exact" && !ui.script.files.length);
                }
                ui.progressive.disabled = false;
                ui.progressive.checked = progressiveScan(build, data.settings);
                temporary = !data.persistent;
                ui.export.disabled = ui.import.disabled = !(data.canTransfer ?? data.persistent);
                showPersistence(persisted);
                shell?.refresh();
                ui.apply.disabled = false;
                ui.start.disabled = !(selected || served);
                if (autoStart && (selected || served)) ui.start.click();
                else if (!selected && !served && !probing && !probeFailed) {
                    say(pickerMessage);
                toParent({ type: "needs-disc" });
                    toParent({ type: "needs-disc" });
                }
                break;
            case "picture-filter":
                pictureFilter(data.display);
                break;
            case "running":
                running = true;
                together?.running();
                selectRenderer(data.gpu);
                pictureFilter(data.display);
                ui.stats.dataset.scale = data.scale;
                ui["game-menu"].hidden = true;
                mode.value = data.mode;
                runUsesDsu = !replaying && data.mode !== "exact";
                dsu.pause(false);
                dsu.setSession(runUsesDsu, runUsesDsu);
                dsu.recenter();
                if (hasRun) {
                    for (const [number, device] of devices) announceRemote(number, device);
                }
                hasRun = true;
                store("rewiind-played:", Date.now());
                playClock ??= setInterval(() => {
                    // Play time for the home menu: running, not paused, page visible.
                    if (!running || Atomics.load(control, PAUSED) || document.hidden) return;
                    let seconds = 0;
                    try { seconds = Number(localStorage.getItem("rewiind-play-seconds:" + handleKey)) || 0; } catch { /* none yet */ }
                    store("rewiind-play-seconds:", seconds + 10);
                }, 10_000);
                if (selected?.length) {
                    store("rewiind-disc-name:", directory ?
                        selected[0].file.webkitRelativePath.split("/")[0] : selected[0].file.name);
                }
                say("Running");
                holdWake(true);
                clearCalibration();
                ui.pause.disabled = ui.reset.disabled = ui.report.disabled = ui.record.disabled = false;
                activeScreen().focus({ preventScroll: true });
                break;
            case "calibration":
                if (observing(calibration.stage) !== observing(data.view.stage)) {
                    graphicsWorker?.postMessage({ type: "observe-pointer", token: ++pointerFrameToken,
                        interval: gpuActive && observing(data.view.stage) ? data.observationInterval : 0 });
                }
                receiveCalibration(data.view, data.items);
                break;
            case "mark-picture": {
                if (calibration.stage !== "mark_ready") break;
                const { picture } = data;
                const header = new DataView(picture.buffer, picture.byteOffset, 8);
                const width = header.getUint32(0, true), height = header.getUint32(4, true);
                const canvas = ui["mark-picture"];
                canvas.width = width;
                canvas.height = height;
                const ctx = canvas.getContext("2d");
                const image = ctx.createImageData(width, height);
                for (let i = 0; i < width * height; i++) {
                    image.data.set(picture.subarray(8 + 3 * i, 11 + 3 * i), 4 * i);
                    image.data[4 * i + 3] = 255;
                }
                ctx.putImageData(image, 0, 0);
                canvas.hidden = false;
                drawCalibration();
                break;
            }
            case "pointer-frame-consumed":
                graphicsWorker?.postMessage(data);
                break;
            case "calibration-error":
                calibrationPending = false;
                if (calibration.stage === "closed") {
                    ui["game-menu"].hidden = false;
                    warn(data.message);
                } else {
                    ui["pointer-error"].textContent = data.message;
                }
                break;
            case "calibration-settings": {
                try {
                    const settings = JSON.parse(ui.settings.value);
                    settings.pointer_calibrations = data.entries;
                    ui.settings.value = JSON.stringify(settings, null, 2);
                } catch { /* preserve the draft */ }
                break;
            }
            case "save-size":
                store("rewiind-save-size:", data.bytes);
                break;
            case "banner":
                store("rewiind-banner:", data.banner);
                break;
            case "navigate": {
                if (embedded) {
                    toParent({ type: "navigate", token: data.token, title: data.title });
                    break;
                }
                const url = new URL("../../index.html", import.meta.url);
                url.searchParams.set(data.token ? "handover" : "next", data.token ?? data.title);
                location.replace(url);
                break;
            }
            case "finished":
                running = false;
                runUsesDsu = false;
                dsu.setSession(true, false);
                holdWake(false);
                mode.value = nextMode;
                clearCalibration();
                say("Capture complete");
                ui.pause.disabled = true;
                ui.capture.disabled = !captures.has(2);
                break;
            case "preparing":
                preparing = `Preparing the game for this browser${data.bytes ? ` (${Math.ceil(data.bytes / 1e6)} MB)` : ""}…`;
                say(preparing);
                break;
            case "compiled":
                compiling = data;
                if (preparing) say("Starting the game…");
                preparing = "";
                startInfo();
                break;
            case "first-frame":
                firstFrame = data.ms;
                startInfo();
                break;
            case "field":
                if (!gpuActive) nativePictureSize = [data.width, data.height * (data.flags & 2 ? 2 : 1)];
                try { if (!gpuActive) paint.field(data); } finally { worker.postMessage({ type: "field-presented" }); }
                break;
            case "stats":
                ui.stats.textContent = `${gpuActive ? "WebGPU" : "Software"} · ${data.speed.toFixed(2)}× guest speed · ${data.fieldMs.toFixed(1)} ms/field · ${data.audioMs.toFixed(0)} ms audio · ${(100 * data.fallback).toFixed(2)}% fallback`;
                Object.assign(ui.stats.dataset, data);
                shell?.stats(data);
                break;
            case "capture":
                if (data.kind === 7) {
                    download(`${build.id}-input.txt`, data.data);
                    break;
                }
                captures.set(data.kind, data.data);
                if (data.kind === 4 && wantReport) {
                    download(`${build.id}-report.json`, data.data);
                    wantReport = false;
                }
                break;
            case "archive":
                download(`${build.id}.rewiind-storage`, data.data);
                break;
        }
    };
    worker.onerror = event => say(event.message || "The machine worker failed.");
    worker.postMessage({
        type: "setup", build, control: control.buffer, input: input.buffer, audio: audio.buffer,
        hidIn: hidInBuffer, hidOut: hidOutBuffer, packets: together?.buffer,
        resume: resumeLaunch, autoResume: resumeLaunch || freshLaunch, earlier: earlierLaunch,
    });

    ui.disc.onchange = () => choose(ui.disc.files, false);
    ui.directory.onchange = () => choose(ui.directory.files, true);
    document.addEventListener("dragover", event => event.preventDefault());
    document.addEventListener("drop", event => { event.preventDefault(); choose(event.dataTransfer.files, false); });

    const pickerMessage = build.channel ? "Choose or drop your channel WAD." :
        "Choose or drop your disc image, or select its extracted directory.";
    const restore = async () => {
        // A disc added on the Rune home (kept in OPFS or IndexedDB) comes first.
        const kept = build.site && await titleDisc(build.handle);
        if (kept) {
            if (!selected && !served) choose([kept], false);
            return;
        }
        if (typeof showOpenFilePicker !== "function") return;
        const handle = await remembered(handleKey);
        if (handle && !selected && await handle.queryPermission({ mode: "read" }) === "granted") {
            const file = await handle.getFile();
            if (!selected && !served) choose([file], false);
        }
    };

    if (typeof showOpenFilePicker === "function") {
        ui.choose.hidden = false;
        ui.choose.onclick = async () => {
            try {
                const [handle] = await showOpenFilePicker();
                choose([await handle.getFile()], false);
                await remembered(handleKey, handle);
            } catch (error) {
                if (error.name !== "AbortError") warn(error.message);
            }
        };
    }

    if (probing) {
        say("Checking for a local disc…");
        probeDisc(build.handle).then(image => {
            if (!probing) return;
            probing = false;
            if (image) {
                served = image;
                ui.start.disabled = !ready;
                if (ready) ui.start.click();
            } else {
                say(pickerMessage);
                restore().catch(() => {});
            }
        }).catch(error => {
            if (!probing) return;
            probing = false;
            autoStart = false;
            probeFailed = true;
            say(`Served disc check failed. ${error.message} ${pickerMessage}`);
        });
    } else {
        restore().catch(() => {});
    }

    async function startAudio() {
        if (!context) {
            context = new AudioContext();
            const audioContext = context;
            audioReady = Promise.all([
                audioContext.audioWorklet.addModule("./audio-worklet.mjs"),
                WebAssembly.compileStreaming(fetch("./audio-stream.wasm")),
            ]).then(([, module]) => {
                const worklet = new AudioWorkletNode(audioContext, "rewiind-audio", {
                    numberOfInputs: 0, numberOfOutputs: 1, outputChannelCount: [2],
                    processorOptions: { module, audio: audio.buffer, control: control.buffer },
                });
                worklet.onprocessorerror = () => warn("The audio worklet stopped.");
                worklet.connect(audioContext.destination);
            });
        }
        // A browser that wants a press on this page first never answers. The game starts then without sound.
        await Promise.race([context.resume(), new Promise(resolve => setTimeout(resolve, 1000))]);
        await audioReady;
    }

    ui.start.onclick = async () => {
        try {
            if (!ready || !(selected?.length || served)) return;
            autoStart = false;
            askPersistence();
            const limit = node => {
                if (!node.value) return undefined;
                if (!node.checkValidity() || !Number.isSafeInteger(node.valueAsNumber)) {
                    throw new Error("Enter a positive whole-number capture limit.");
                }
                return node.valueAsNumber;
            };
            const frames = limit(ui.fields);
            const max_cycles = limit(ui.cycles);
            const capture = frames !== undefined || max_cycles !== undefined;
            if (!served || navigator.userActivation?.isActive) {
                startAudio().catch(error => warn(`Audio unavailable. ${error.message}`));
            }
            const scriptFile = ui.script.files[0];
            const captureSelected = new URLSearchParams(location.search).get("capture") === "selected";
            if (replaying && !scriptFile) {
                extensions = remoteExtensions(displaySettings);
                phoneLayouts.fill(undefined);
                dsuExtensions.fill(undefined);
            }
            replaying = !!scriptFile;
            runUsesDsu = !replaying && nextMode !== "exact" && (!capture || captureSelected);
            dsu.setSession(runUsesDsu, runUsesDsu);
            sample();
            const script = await scriptFile?.text();
            captures.clear();
            ui.capture.disabled = true;
            startTiming();
            say(preparing || "Starting the game…");
            startStep("waits for the graphics");
            await graphicsReady;
            startStep("graphics ready");
            if (build.site && ui.home.disabled) return;
            const global = await readGlobalDisplay();
            const session = await together?.open();
            if (session) toParent({ type: "lobby" });
            const { effective } = resolveDisplay(global, displaySettings, displayIdentity(build), graphicsCapability);
            selectRenderer(effective.renderer === "gpu");
            startInfo();
            showExtensions();
            worker.postMessage({
                type: "start", files: selected, disc: served, options: {
                    directory, script, frames, max_cycles, capture, frame_hashes: capture,
                    channel: !!build.channel, launched, together: session,
                    unpaced: ui.unpaced.checked, console: build.console, capability: graphicsCapability,
                    // `?capture=selected` keeps the selected mode in a capture instead of Exact
                    // settings, so a scripted Play run can be captured and timed.
                    captureSelected,
                },
            });
        } catch (error) {
            say(error.message);
            toParent({ type: "lobby" });
            together?.failed(error);
        }
    };
    const goHome = ended => {
        if (!build.site || ui.home.disabled) return;
        if (together?.playing && ended !== true) return together.leave();
        ui.home.disabled = true;
        worker.postMessage({ type: "home" });
    };
    ui.home.onclick = () => goHome();
    for (const screen of [ui.screen, ui["gpu-screen"]]) {
        screen.addEventListener("pointerdown", () => {
            if (running) startAudio().catch(error => warn(error.message));
        });
    }
    document.addEventListener("keydown", () => {
        if (running && served && (!context || context.state === "suspended")) {
            startAudio().catch(error => warn(error.message));
        }
    });
    function setPaused(paused) {
        // The others would have to wait.
        if (!together) Atomics.store(control, PAUSED, Number(paused));
        // The HOME screen keeps the DSU pointer (the guest is paused under it).
        dsu.pause(paused && !shell);
        sample();
        wake(control);
        say(paused ? "Paused" : "Running");
    }

    function showMenu(show) {
        if (!running || calibrating()) return;
        if (shell) {
            if (show !== shell.isOpen()) shell.toggle();
            return;
        }
        renderMenu();
        ui["game-menu"].hidden = !show;
        if (embedded && show) phones.panelShown(true);
        setPaused(show);
        if (show) ui["menu-actions"].querySelector("button")?.focus({ preventScroll: true });
        else activeScreen().focus({ preventScroll: true });
    }

    async function openDisplaySettings() {
        if (running && !menuOpen()) showMenu(true);
        const global = await readGlobalDisplay();
        globalDisplay = global ?? {};
        await graphicsReady;
        showDisplayForm(ui["display-settings"], {
            global, settings: displaySettings, identity: displayIdentity(build), capability: graphicsCapability, running,
        }, edit => new Promise((resolve, reject) => {
            displayResult = { resolve, reject };
            worker.postMessage({ type: "display-edit", ...edit });
        }));
    }
    ui["open-display-settings"].onclick = () => openDisplaySettings().catch(error => warn(error.message));
    ui["display-settings"].onclose = () => {
        held.clear();
        pointerButtons = 0;
        sample();
    };

    function renderMenu() {
        ui["menu-actions"].replaceChildren();
        ui["pointer-mapping"].hidden = !calibration.available;
        ui["pointer-mapping"].textContent = `Pointer mapping · ${calibration.mapping ?? "Generic"}`;
        ui["auto-calibration-status"].hidden = !calibration.status;
        ui["auto-calibration-status"].textContent = calibration.status ?? "";
        const actions = {
            resume: () => showMenu(false),
            reset,
            home: goHome,
            settings: () => openDisplaySettings().catch(error => warn(error.message)),
            "toggle-speed": () => { ui.stats.hidden = !ui.stats.hidden; },
            "save-recording": () => worker.postMessage({ type: "record" }),
            "calibrate-pointer": () => startCalibration("start"),
            "auto-calibrate-pointer": () => startCalibration("auto"),
            "clear-automatic-calibration": () => sendCalibration("clear"),
            "reset-pointer-calibration": () => sendCalibration("reset"),
        };
        for (const [label, action] of menuItems) {
            if (!actions[action]) continue;
            const button = document.createElement("button");
            button.id = "menu-" + action;
            button.textContent = label;
            button.onclick = actions[action];
            ui["menu-actions"].append(button);
        }
        if (running && build.console !== "GameCube") ui["menu-actions"].append(...presentRemotes().map(extensionButton));
        if (phones.available && !embedded) {
            const button = document.createElement("button");
            button.id = "menu-phone";
            button.textContent = "Connect a phone";
            button.onclick = () => phones.showCode();
            ui["menu-actions"].append(button);
        }
        if (dsu.available && !embedded) {
            const button = document.createElement("button");
            button.textContent = "DSU motion app";
            button.onclick = () => phones.showDsu();
            ui["menu-actions"].append(button);
        }
    }

    function startCalibration(action) {
        calibrationPending = true;
        shell?.place();
        sample();
        ui["game-menu"].hidden = true;
        sendCalibration(action);
    }

    function sendCalibration(action, point = [0, 0]) {
        ui["pointer-error"].textContent = "";
        worker.postMessage({ type: "calibrate", action: calibrationAction[action], point });
    }

    function clearCalibration() {
        if (observing(calibration.stage)) {
            graphicsWorker?.postMessage({ type: "observe-pointer", token: ++pointerFrameToken, interval: 0 });
        }
        calibrationPending = false;
        calibration = { stage: "closed" };
        menuItems = [];
        ui["game-menu"].hidden = true;
        drawCalibration();
    }

    function receiveCalibration(view, items) {
        const wasOpen = calibrating();
        const wasPending = calibrationPending;
        calibrationPending = false;
        calibration = view;
        menuItems = items;
        shell?.place();
        shell?.refresh();
        if (!ui["game-menu"].hidden) renderMenu();
        if (wasOpen && view.stage === "closed") {
            showMenu(true);
        } else if (wasPending && calibrating()) {
            activeScreen().focus({ preventScroll: true });
            sample();
            setPaused(false);
        }
        if (view.target) {
            ui["target-x"].value = view.target[0];
            ui["target-y"].value = view.target[1];
        }
        drawCalibration();
    }

    function drawCalibration() {
        const active = calibration.stage !== "closed";
        ui["pointer-controls"].hidden = !active;
        ui.pause.disabled = !running || calibrating();
        const screen = activeScreen();
        const probing = calibration.stage === "probing";
        const ready = calibration.stage === "mark_ready";
        const markPicture = ui["mark-picture"];
        if (!ready) markPicture.hidden = true;
        screen.style.cursor = sampling() || probing || marking() ? "none" : "";
        const target = ready && !markPicture.hidden ? picturePoint(cursor) : calibration.target;
        const rect = screen.getBoundingClientRect();
        const container = ui.display.getBoundingClientRect();
        if (ready && !markPicture.hidden) Object.assign(markPicture.style, {
            left: (rect.left - container.left) + "px", top: (rect.top - container.top) + "px",
            width: rect.width + "px", height: rect.height + "px",
        });
        ui["pointer-reticle"].hidden = !target;
        if (target) {
            ui["pointer-reticle"].style.left = (rect.left - container.left + rect.width * target[0]) + "px";
            ui["pointer-reticle"].style.top = (rect.top - container.top + rect.height * target[1]) + "px";
        }
        ui["pointer-target"].hidden = !sampling();
        ui["pointer-save"].hidden = calibration.stage !== "preview";
        const saved = calibration.stage === "saved";
        ui["pointer-undo"].hidden = !saved;
        ui["pointer-mark"].hidden = !(calibration.stage === "failed" && calibration.markable);
        ui["pointer-cancel-mark"].hidden = !marking();
        ui["pointer-retry"].hidden = sampling() || probing || marking() || saved;
        ui["pointer-cancel"].hidden = probing || marking();
        ui["pointer-cancel"].textContent = saved ? "Close" : "Cancel";
        ui["pointer-prompt"].textContent = calibration.prompt ?? "";
        if (calibration.status) ui["pointer-error"].textContent = calibration.status;
    }

    for (const action of ["save", "undo", "cancel", "retry", "mark", "cancel-mark"]) ui["pointer-" + action].onclick = () => sendCalibration(action);
    ui["target-x"].onchange = ui["target-y"].onchange = () => sendCalibration(
        "target", [ui["target-x"].valueAsNumber, ui["target-y"].valueAsNumber]);
    ui.pause.onclick = () => showMenu(!menuOpen());
    function reset() {
        if (together) return toast("You can't restart a game that you play together.");
        startTiming();
        worker.postMessage({ type: "reset" });
    }
    ui.reset.onclick = reset;
    ui.report.onclick = () => {
        if (!running && captures.has(4)) download(`${build.id}-report.json`, captures.get(4));
        else {
            wantReport = true;
            worker.postMessage({ type: "report" });
        }
    };
    ui.volume.oninput = () => Atomics.store(control, AUDIO_VOLUME, Number(ui.volume.value));
    ui.mute.onchange = () => Atomics.store(control, AUDIO_MUTE, Number(ui.mute.checked));
    ui.export.onclick = () => worker.postMessage({ type: "export" });
    ui.import.onchange = async () => {
        try {
            const file = ui.import.files[0];
            if (!file) return;
            if (file.size > maxSlotBytes) throw new Error(`Storage archive exceeds ${maxSlotBytes / 1024 / 1024} MiB.`);
            const data = await file.arrayBuffer();
            if (selected) startTiming();
            worker.postMessage({ type: "import", data: new Uint8Array(data) }, [data]);
        } catch (error) {
            say(error.message);
        } finally {
            ui.import.value = "";
        }
    };
    function applySettings(changes, update) {
        try {
            const settings = JSON.parse(ui.settings.value);
            if (!settings || typeof settings !== "object" || Array.isArray(settings)) throw new Error("Settings must be a JSON object.");
            Object.assign(settings, changes);
            if ("progressive_scan" in settings && typeof settings.progressive_scan !== "boolean") {
                throw new Error("progressive_scan must be true or false.");
            }
            update?.(settings);
            mapping(settings);
            if (selected) startTiming();
            worker.postMessage({ type: "settings", settings });
            return true;
        } catch (error) {
            say(error.message);
            return false;
        }
    }
    ui.apply.onclick = () => applySettings();
    mode.onchange = () => {
        if (!applySettings(mode.value === "play" ? { play: true } : exactOptions)) {
            mode.value = nextMode;
        }
    };
    ui.progressive.onchange = () => {
        if (!applySettings(undefined, settings => setProgressiveScan(build, settings, ui.progressive.checked))) {
            ui.progressive.checked = !ui.progressive.checked;
        }
    };
    ui.capture.onclick = () => {
        for (const [kind, data] of captures) download(`${build.id}-${names[kind]}.json`, data);
    };

    const held = new Set();
    const scratch = new Uint8Array(INPUT_BYTES);
    let cursor, pointerButtons = 0, guideSince, guideOpened;
    // Motion (spec 06 section 7.2): one state per Remote, the mouse anywhere in the window, and
    // where each swing key went down.
    const remoteMotion = [0, 1, 2, 3].map(() => new RemoteMotion(performance.now()));
    const swingKeys = { remote: "swing", nunchuk: "swing_nunchuk" };
    let mouse, swingOrigins = {}, swingFrozen;
    const wheel = new WheelTurn(() => sample());
    const swingState = () => {
        const state = {};
        for (const [part, name] of Object.entries(swingKeys)) {
            const key = bindings.motionKeys[name];
            const usable = part === "remote" || (dsuExtensions[0]?.kind ?? extensions[0]) === "nunchuk";
            if (!running || !usable || !key || !held.has(key)) {
                delete swingOrigins[part];
                continue;
            }
            swingOrigins[part] ??= mouse;
            const origin = swingOrigins[part];
            const scale = bindings.swingStrength / (activeScreen().getBoundingClientRect().height || 1);
            // Metres: right and up positive.
            state[part] = origin && mouse ? [(mouse[0] - origin[0]) * scale, (origin[1] - mouse[1]) * scale] : [0, 0];
        }
        if (!state.remote && !state.nunchuk) {
            swingFrozen = undefined;
            wheel.clear();
            return undefined;
        }
        if (state.remote) state.turn = wheel.degrees;
        else wheel.clear();
        // The pointer as it was when the first swing key went down, even if off the picture.
        swingFrozen ??= { point: picturePoint(cursor) };
        return { ...state, point: swingFrozen.point };
    };
    document.addEventListener("pointermove", event => { mouse = [event.clientX, event.clientY]; }, { capture: true });
    // During a swing the wheel turns the Remote, and the page stays where it is.
    document.addEventListener("wheel", event => {
        if (!running || !held.has(bindings.motionKeys.swing)) return;
        event.preventDefault();
        wheel.add(event);
        sample();
    }, { capture: true, passive: false });
    document.addEventListener("pointerdown", event => { mouse = [event.clientX, event.clientY]; }, { capture: true });
    const learned = loadLearned();
    const connected = () => Array.from(navigator.getGamepads?.() ?? []);
    // The port resolver over what is connected now. A title runs one console, so its players'
    // controllers follow that console's ports; DSU and phones follow each port's own kind.
    // WebHID Remotes keep the machine worker's driver order.
    const routing = (now = performance.now()) => {
        const present = connected();
        const phoneSlots = phones.slots();
        const targets = runUsesDsu ? dsu.targets(now) : { gamecube: [], remote: [], assigned: [] };
        const routes = [];
        targets.remote.forEach((source, player) => {
            if (source) routes.push({ server: 0, slot: source.slot, target: `r${player + 1}`, live: true });
        });
        targets.gamecube.forEach((source, player) => {
            if (source) routes.push({ server: 0, slot: source.slot, target: `g${player + 1}`, live: true });
        });
        const resolved = resolvePorts(savedPorts, {
            gamepads: present.map(pad => pad ? { name: pad.id } : null),
            keyboard: true,
            phones: [0, 1, 2, 3].map(slot => !!phoneSlots[slot]),
            dsu: routes,
        });
        const kind = build.console === "GameCube" ? "gamecube" : "remote";
        const padOf = feed => feed.main?.startsWith("pad") ? present[Number(feed.main.slice(3))] ?? undefined : undefined;
        const dsuOf = (feed, list) => {
            if (!feed.main?.startsWith("dsu")) return undefined;
            const slot = Number(feed.main.split(".")[1]);
            return list.find(source => source?.slot === slot);
        };
        return {
            pads: resolved[kind].map(padOf),
            keyboardSlot: resolved[kind].findIndex(feed => feed.keyboard),
            phones: resolved.remote.map(feed => feed.phone === null ? undefined : phoneSlots[feed.phone]),
            targets: {
                ...targets,
                gamecube: resolved.gamecube.map(feed => dsuOf(feed, targets.gamecube)),
                remote: resolved.remote.map(feed => dsuOf(feed, targets.remote)),
            },
        };
    };
    const slotPads = () => routing().pads;
    const sample = () => {
        const now = performance.now();
        const routed = routing(now);
        const pads = routed.pads;
        const phoneSlots = routed.phones;
        const targets = routed.targets;
        const effectiveExtensions = extensions.map((page, slot) => {
            if (replaying || build.console === "GameCube") return page;
            const phone = phoneSlots[slot];
            const kind = phoneExtension(phone);
            const { config, selection } = targets.assigned[slot] ?? {};
            const live = targets.remote[slot];
            const known = phoneLayouts[slot];
            const layoutChanged = !known || known.present !== !!phone || known.kind !== kind;
            if (layoutChanged) {
                phoneLayouts[slot] = { present: !!phone, kind };
                if (kind) {
                    setExtension(slot, kind, { resample: false, announce: !live || config?.extension === "page" });
                    page = extensions[slot];
                }
                showExtensions();
            }
            const extension = remoteExtension(page, config, selection, live, dsuExtensions[slot],
                pageExtensionChanged.delete(slot) || (layoutChanged && !!kind));
            dsuExtensions[slot] = extension;
            return extension.kind;
        });
        gate.pressed = false;
        pressedControls(pads, learned, held, picturePoint(cursor), pointerButtons, bindings, input, scratch, control, gate, {
            now, swing: swingState(), remotes: remoteMotion, extensions: effectiveExtensions, phones: phoneSlots, dsu: targets,
            shellHome: !!shell || embedded, keyboardSlot: routed.keyboardSlot,
        });
        if (gate.pressed && calibration.stage === "probing") sendCalibration("cancel");
        // The in-game menu opens on a Home or Guide hold (spec 09 section 5).
        if (pads.some(pad => pad && readSource(pad, padMapping(pad, learned), "home") > 0.5) && document.hasFocus()) {
            const now = performance.now();
            guideSince ??= now;
            if (!guideOpened && now - guideSince >= 1000) {
                guideOpened = true;
                showMenu(true);
            }
        } else {
            guideSince = undefined;
            guideOpened = false;
        }
        // Remotes (WebHID, phones, DSU) navigate the Rune HOME screen like the gamepads, and
        // their HOME opens it (it never reaches the guest while the shell is there).
        // Real Remotes by the player slot the machine worker's driver gave them (with their IR
        // pointer), buttons from their reports (HOME never reaches the driver); a Remote the
        // driver has not taken yet goes after them.
        const remotes = [];
        const placed = new Set();
        for (let slot = 0; slot < 4; slot++) {
            const base = REAL_REMOTES + slot * REAL_REMOTE_WORDS;
            const flags = Atomics.load(control, base);
            const device = Atomics.load(control, base + 1);
            if (!(flags & 1) || !hidButtons.has(device)) continue;
            placed.add(device);
            const pointer = flags & 2 ? [Atomics.load(control, base + 2) / 1e6, Atomics.load(control, base + 3) / 1e6] : null;
            remotes.push({ slot, source: "hid", buttons: hidButtons.get(device), pointer });
        }
        for (const [device, buttons] of hidButtons) {
            if (!placed.has(device)) remotes.push({ slot: remotes.length, source: "hid", buttons, pointer: null });
        }
        phoneSlots.forEach((phone, slot) => {
            if (phone && !phone.unknown) {
                const pointer = phone.flags & POINTER ? phone.pointer : null;
                remotes.push({ slot, source: "phone", buttons: menuButtons(phone), pointer });
            }
        });
        targets.remote.forEach((target, slot) => {
            const mapped = target && mapRemote(target.report, effectiveExtensions[slot], target.config);
            if (mapped) remotes.push({ slot, source: "dsu", buttons: mapped.buttons ?? 0, pointer: target.point ?? null });
        });
        remotes.sort((a, b) => a.slot - b.slot);
        const padInputs = padSamples(pads, learned);
        lastInputs = { pads: padInputs, remotes };
        // A Remote's HOME opens and closes the HOME screen; the shell never sees it as a button.
        const remoteHome = remotes.some(remote => remote.buttons & REMOTE.home);
        // Opening it samples the input again, where this press is no new one.
        const isNew = remoteHome && !remoteHomeHeld;
        remoteHomeHeld = remoteHome;
        if (running && isNew) {
            if (shell) shell.toggle();
            else if (embedded) showMenu(!menuOpen());
        }
        // The Rune HOME screen takes the controllers while open, mapped as on the desktop; a
        // Remote pointing at it moves the hand cursor and its A clicks.
        if (shell?.isOpen() && document.visibilityState !== "hidden") {
            const pointed = handCursor.update(shell.canvas, remotes);
            shell.pads([...padInputs, ...pointed.map(remote => remoteSample(remote.buttons & ~REMOTE.home))]);
        } else {
            handCursor.hide();
        }
    };
    phoneInput = sample;
    const motors = [undefined, undefined, undefined, undefined];
    let lastRefresh, refresh;
    const poll = stamp => {
        // Reuse the gamepad poll without waiting for the next tick.
        refresh = refreshTrack(refresh, stamp - lastRefresh);
        lastRefresh = stamp;
        const steady = refresh.score >= 3;
        Atomics.store(control, PERIOD_US, steady ? Math.round(refresh.period * 1000) : 0);
        Atomics.store(control, REFRESH_US, steady ? Math.round((performance.timeOrigin + stamp) * 1000) : 0);
        sample();
        const mask = Atomics.load(control, RUMBLE);
        phones.rumble(running ? mask : 0);
        const now = performance.now();
        slotPads().forEach((pad, slot) => {
            const on = running && !!(mask & (0x11 << slot));
            motors[slot] = driveRumble(pad, on, motors[slot], now);
        });
        if (learning) learnStep();
        requestAnimationFrame(poll);
    };
    window.addEventListener("gamepadconnected", () => { sample(); showPads(); });
    window.addEventListener("gamepaddisconnected", () => { sample(); showPads(); });

    // Learn mode for non-standard pads, saved per controller identifier.
    let learning;
    function showPads() {
        showExtensions();
        const pads = slotPads();
        ui.pads.replaceChildren(...pads.map((pad, slot) => {
            const row = document.createElement("li");
            if (!pad) {
                row.textContent = `${slot + 1}: none`;
                return row;
            }
            const kind = isStandard(pad) ? "standard mapping"
                : learned[pad.id] ? "learned mapping" : "non-standard, not learned";
            row.textContent = `${slot + 1}: ${pad.id} (${kind}) `;
            if (!isStandard(pad)) {
                const learn = document.createElement("button");
                learn.textContent = "Learn";
                learn.onclick = () => {
                    learning = { index: pad.index, id: pad.id, learner: learner(pad) };
                    ui["learn-skip"].hidden = false;
                    learnStep();
                };
                row.append(learn);
                if (learned[pad.id]) {
                    const forget = document.createElement("button");
                    forget.textContent = "Forget";
                    forget.onclick = () => { delete learned[pad.id]; saveLearned(learned); showPads(); };
                    row.append(" ", forget);
                }
            }
            return row;
        }));
    }
    function learnStep() {
        shell?.refresh();
        const pad = connected()[learning.index];
        if (!pad || pad.id !== learning.id) {
            ui.learning.textContent = "The controller disconnected.";
            learning = undefined;
            ui["learn-skip"].hidden = true;
            return;
        }
        learning.learner.sample(pad);
        if (learning.learner.done) {
            learned[learning.id] = learning.learner.map;
            saveLearned(learned);
            ui.learning.textContent = `Learned ${Object.keys(learning.learner.map).length} inputs for ${learning.id}.`;
            learning = undefined;
            ui["learn-skip"].hidden = true;
            showPads();
            return;
        }
        const name = learning.learner.source;
        ui.learning.textContent = name.endsWith("_x") ? `Push ${name.replace("_x", " stick")} right`
            : name.endsWith("_y") ? `Push ${name.replace("_y", " stick")} up`
                : `Press ${name.replaceAll("_", " ")}`;
    }
    ui["learn-skip"].onclick = () => { learning?.learner.skip(); if (learning) learnStep(); };
    showPads();
    setInterval(showPads, 2000);

    // Real Wii Remotes over WebHID (Chromium-based browsers).
    const hidIn = hidRing(hidInBuffer);
    const hidOut = hidRing(hidOutBuffer);
    const devices = new Map();
    let nextDevice = 1;
    const relay = (kind, number, payload) => {
        if (!hidIn.write(kind, number, payload)) warn("Wii Remote reports are arriving faster than the machine reads them.");
        wake(control);
    };
    const announceRemote = (number, device) =>
        relay(HID_CONNECTED, number, new TextEncoder().encode(device.productName || "Nintendo RVL-CNT-01"));
    async function attachRemote(device) {
        if ([...devices.values()].includes(device)) return;
        try {
            if (!device.opened) await device.open();
        } catch (error) {
            warn(`Could not open ${device.productName}: ${error.message}`);
            return;
        }
        const number = nextDevice++;
        devices.set(number, device);
        device.oninputreport = event => {
            const data = new Uint8Array(event.data.buffer, event.data.byteOffset, event.data.byteLength);
            const payload = new Uint8Array(1 + data.length);
            payload[0] = event.reportId;
            payload.set(data, 1);
            const buttons = reportButtons(event.reportId, data);
            if (buttons !== undefined) {
                hidButtons.set(number, buttons);
                // HOME is the shell's (as on the desktop): the guest never sees it.
                if (shell) payload[2] &= ~REMOTE.home;
                sample();
            }
            relay(HID_REPORT, number, payload);
        };
        announceRemote(number, device);
        ui.remotes.textContent = `${devices.size} Wii Remote${devices.size === 1 ? "" : "s"} connected.`;
    }
    const wiiRemotes = [{ vendorId: 0x057e, productId: 0x0306 }, { vendorId: 0x057e, productId: 0x0330 }];
    if (navigator.hid) {
        ui["connect-remote"].onclick = async () => {
            try {
                for (const device of await navigator.hid.requestDevice({ filters: wiiRemotes })) await attachRemote(device);
            } catch (error) {
                warn(error.message);
            }
        };
        navigator.hid.addEventListener("disconnect", ({ device }) => {
            for (const [number, known] of devices) {
                if (known === device) {
                    devices.delete(number);
                    hidButtons.delete(number);
                    relay(HID_DISCONNECTED, number);
                }
            }
            ui.remotes.textContent = `${devices.size} Wii Remote${devices.size === 1 ? "" : "s"} connected.`;
        });
        navigator.hid.getDevices().then(async known => {
            for (const device of known) {
                if (wiiRemotes.some(filter => filter.vendorId === device.vendorId && filter.productId === device.productId)) {
                    await attachRemote(device);
                }
            }
        }).catch(() => {});
        const outgoing = new Uint8Array(64);
        setInterval(() => {
            for (let length; (length = hidOut.read(outgoing)) >= 0;) {
                const { device, payload } = parsePacket(outgoing.subarray(0, Math.min(length, outgoing.length)));
                const target = devices.get(device);
                if (target && payload.length) {
                    target.sendReport(payload[0], payload.slice(1)).catch(error => warn(`Wii Remote: ${error.message}`));
                }
            }
        }, 4);
    } else {
        ui["connect-remote"].disabled = true;
        ui.remotes.textContent = "This browser lacks WebHID. Safari and Firefox do not support it; use a Chromium-based browser for real Wii Remotes.";
    }
    ui.record.onclick = () => worker.postMessage({ type: "record" });
    function picturePoint(position) {
        if (!position) return;
        const rect = activeScreen().getBoundingClientRect();
        const x = (position[0] - rect.left) / rect.width;
        const y = (position[1] - rect.top) / rect.height;
        if (x >= 0 && x <= 1 && y >= 0 && y <= 1) return [x, y];
    }
    // Page hotkeys by binding name.
    const hotkeys = {
        extension: () => { if (build.console !== "GameCube") toggleExtension(0); },
        fullscreen: toggleFullscreen,
        recenter_dsu_pointer: () => dsu.recenter(),
    };
    const hotkey = code => {
        for (const [name, action] of Object.entries(hotkeys)) if (bindings.motionKeys[name] === code) action();
    };
    const resize = new ResizeObserver(entries => {
        sizePicture(entries.find(entry => entry.target === activeScreen())?.devicePixelContentBoxSize?.[0]);
        drawCalibration();
        sample();
    });
    window.addEventListener("resize", () => sizePicture());
    const observationBox = "devicePixelContentBoxSize" in ResizeObserverEntry.prototype
        ? "device-pixel-content-box" : "content-box";
    resize.observe(ui.screen, { box: observationBox });
    resize.observe(ui["gpu-screen"], { box: observationBox });
    poll();
    document.addEventListener("keydown", event => {
        if (event.code === "F1" && build.site) {
            event.preventDefault();
            goHome();
            return;
        }
        if (ui["display-settings"].open) return;
        // Escape leaves full screen first (the browser's rule); the next one opens the menu.
        if (event.code === "Escape" && !event.repeat && running && !document.fullscreenElement
            && !(shell && event.target === shell.canvas)) {
            event.preventDefault();
            if (calibrating()) sendCalibration("cancel");
            else showMenu(!menuOpen());
            return;
        }
        if (shell && running && event.target !== shell.canvas) {
            // The HOME screen takes the arrows, Enter and Backspace from anywhere on the page;
            // keys on its own canvas are Rune's.
            const steps = { ArrowLeft: "left", ArrowRight: "right", ArrowUp: "up", ArrowDown: "down", Enter: "select", Backspace: "back", PageUp: "page-left", PageDown: "page-right" };
            if (shell.isOpen() && Object.hasOwn(steps, event.code)) {
                event.preventDefault();
                shell.navigate(steps[event.code]);
                return;
            }
            // The overlay's shortcut (F3 unless changed) never reaches the game.
            if (!shell.isOpen() && /^F([2-9]|1[0-2])$/.test(event.code) && event.code.toLowerCase() === shell.shortcut()) {
                event.preventDefault();
                if (!event.repeat) shell.key(event.code.toLowerCase());
                return;
            }
        }
        if (shell && event.target === shell.canvas) return;
        const onScreen = event.target === activeScreen();
        // Motion keys and hotkeys work while a title runs wherever focus is, except in a text
        // field; Space and Tab neither press a focused button nor move focus (spec 06 7.2).
        const typing = !!event.target.closest?.("input, textarea, select");
        const gameKey = running && !typing && !calibrating() && !menuOpen()
            && Object.values(bindings.motionKeys).includes(event.code);
        if (!onScreen && !gameKey && !calibrating() && !menuOpen()) return;
        if (onScreen && !calibrating()) {
            if (event.code === "KeyP" && !event.repeat) showMenu(!menuOpen());
            if (event.code === "F5" && !event.repeat) reset();
        }
        if (gameKey && !event.repeat) hotkey(event.code);
        held.add(event.code);
        if (onScreen || gameKey) event.preventDefault();
        sample();
    });
    document.addEventListener("keyup", event => { if (held.delete(event.code)) sample(); });
    const clear = () => { held.clear(); cursor = undefined; pointerButtons = 0; sample(); };
    window.addEventListener("blur", clear);
    window.addEventListener("pagehide", () => phones.close());
    // Keep where the game was when the tab closes (spec 06e section 5). The browser takes the worker's
    // files away once this returns, so this stays until the place is written, mostly a tenth of a second.
    // Before the first game runs there is nothing to keep, and the worker can be busy for long.
    let left = false;
    window.addEventListener("pagehide", () => {
        if (left) return;
        left = true;
        const before = Atomics.load(control, LEFT), until = performance.now() + (hasRun ? 1000 : 0);
        worker.postMessage({ type: "state", op: "quit" });
        while (Atomics.load(control, LEFT) === before && performance.now() < until);
        // Also lets go of the files that a start has just opened.
        worker.terminate();
    });
    // The Back button can bring this page back without its worker.
    window.addEventListener("pageshow", event => { if (event.persisted) location.reload(); });
    // Firefox keeps no page for its Back button that listens for this.
    window.addEventListener("unload", () => {});
    const handlePointer = (type, event) => {
        cursor = [event.clientX, event.clientY];
        pointerButtons = event.buttons;
        if (type === "pointerdown" && calibration.stage === "probing") sendCalibration("cancel");
        if (type === "pointerdown" && event.target === activeScreen() && event.button === 0
            && (sampling() || (calibration.stage === "mark_ready" && !ui["mark-picture"].hidden))) {
            const point = picturePoint(cursor);
            if (point) sendCalibration(sampling() ? "sample" : "sample-mark", point);
        }
        if (calibration.stage === "mark_ready") drawCalibration();
        sample();
    };
    for (const type of ["pointerdown", "pointerup", "pointermove"]) {
        document.addEventListener(type, event => {
            if (event.target !== activeScreen()) handlePointer(type, event);
        });
    }
    const storedJson = key => {
        try { return JSON.parse(localStorage.getItem(key) ?? "null"); } catch { return null; }
    };
    // The page's side of the Rune shell's pages (phone pairing, pointer calibration, pad
    // learning, Nunchuk and swing, storage, downloads): JSON calls through
    // `globalThis.rewiindShell` (shell.mjs), answered from the page's own state.
    function shellCalls() {
        const encode = bytes => {
            let text = "";
            for (let i = 0; i < bytes.length; i += 0x8000) text += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
            return btoa(text);
        };
        return {
            state: () => ({
                title: gameName ?? build.title ?? build.id ?? "",
                console: String(build.console).toLowerCase() === "gamecube" ? "gamecube" : "wii",
                remotes: { present: presentRemotes(), extensions: [...extensions], swingStrength: bindings.swingStrength, real: devices.size },
                pads: slotPads().flatMap((pad, slot) => pad ? [{ slot, id: pad.id, standard: isStandard(pad), learned: !!learned[pad.id] }] : []),
                learning: learning ? { id: learning.id, source: learning.learner.source ?? null, prompt: ui.learning.textContent, done: learning.learner.done }
                    : ui.learning.textContent ? { id: null, source: null, prompt: ui.learning.textContent, done: true } : null,
                calibration,
                calibrationItems: menuItems,
                phone: phones.info(),
                storage: { persistent: !temporary && persisted, enabled: !ui.export.disabled },
                downloads: { report: !ui.report.disabled, recording: !ui.record.disabled, capture: !ui.capture.disabled },
                saveStates: stateSlots,
                statePictures: stateReports,
            }),
            statePicture: slot => statePictures[slot - 1] ? [...statePictures[slot - 1]] : null,
            // HOME's Controllers pages (the Rune home's own pages over the title) read and save
            // the controls and the DSU relay's server where the home page keeps them. Saved
            // ports and bindings apply to the running title at once.
            settings: () => ({
                display: {
                    ...globalDisplay,
                    display_overrides: displaySettings.display_overrides,
                },
                identity: displayIdentity(build),
                capabilities: graphicsCapability,
                sound: {
                    volume: Atomics.load(control, AUDIO_VOLUME) / 1000,
                    mute: !!Atomics.load(control, AUDIO_MUTE),
                },
                overlay: storedJson("rewiind-overlay") ?? {},
                dsu: storedJson("rewiind-dsu") ?? {},
            }),
            pictureSize: () => nativePictureSize ?? null,
            pictureShown: () => (gpuActive ? shownPicture : paint.shown()) ?? null,
            saveDisplay({ edits, inherit, allGames }) {
                if (displayResult) throw new Error("A display change is still being applied.");
                const identity = displayIdentity(build);
                const changes = Object.fromEntries(Object.entries(edits).map(([key, value]) =>
                    [key, inherit.includes(key) ? undefined : value]));
                const useGlobal = allGames || !identity;
                const nextGlobal = useGlobal ? combineDisplayEdits(globalDisplay, undefined, changes) : globalDisplay;
                const nextSettings = useGlobal ? displaySettings : combineDisplayEdits(displaySettings, identity, changes);
                const saved = resolveDisplay(nextGlobal, nextSettings, identity, graphicsCapability);
                const next = resolveDisplay(nextGlobal, combineDisplayEdits(nextSettings, identity, {
                    renderer: gpuActive ? "gpu" : "software",
                }), identity, graphicsCapability);
                const oldGlobal = globalDisplay, oldSettings = displaySettings;
                globalDisplay = nextGlobal;
                displaySettings = nextSettings;
                displayResult = {
                    resolve: () => shell?.status(saved.effective.renderer !== (gpuActive ? "gpu" : "software")
                        ? "After a restart: Renderer." : "Settings applied."),
                    reject: error => {
                        globalDisplay = oldGlobal;
                        displaySettings = oldSettings;
                        shell?.status(error.message);
                    },
                };
                worker.postMessage({ type: "display-edit", allGames: useGlobal, edits: changes, effective: next.effective });
            },
            saveSound(sound) {
                localStorage.setItem("rewiind-sound", JSON.stringify(sound));
                ui.volume.value = String(Math.round(sound.volume * 1000));
                ui.mute.checked = sound.mute;
                Atomics.store(control, AUDIO_VOLUME, Number(ui.volume.value));
                Atomics.store(control, AUDIO_MUTE, Number(sound.mute));
            },
            overlay: () => storedJson("rewiind-overlay") ?? {},
            saveOverlay(value) { localStorage.setItem("rewiind-overlay", JSON.stringify(value)); },
            controls: () => storedJson("rewiind-controls") ?? {},
            saveControls(config) {
                localStorage.setItem("rewiind-controls", JSON.stringify(config));
                const controls = withControls(displaySettings, config);
                bindings = mapping(controls);
                ui["swing-strength"].value = ui["swing-strength-value"].value = bindings.swingStrength;
                savedPorts = readPorts(controls.controller_ports, controls.controller_slots);
            },
            sources: () => ({
                gamepads: [...(navigator.getGamepads?.() ?? [])].map(pad => pad ? { name: pad.id } : null),
                keyboard: true,
                phones: true,
                hid: !!navigator.hid,
            }),
            saveDsu(server) {
                if (server) localStorage.setItem("rewiind-dsu", JSON.stringify(server));
                else localStorage.removeItem("rewiind-dsu");
            },
            setExtension({ slot, kind }) {
                if (kind !== "none" && kind !== "nunchuk") throw new Error("Unknown extension.");
                setExtension(slot, kind);
            },
            setSwing({ strength }) {
                bindings.swingStrength = Math.min(2, Math.max(0.5, Number(strength) || 1));
                ui["swing-strength"].value = ui["swing-strength-value"].value = bindings.swingStrength;
                savePageSettings({ swing_strength: bindings.swingStrength });
            },
            learn({ action, slot }) {
                const pad = slotPads()[slot];
                if (action === "start") {
                    if (!pad) throw new Error("No controller in that slot.");
                    learning = { index: pad.index, id: pad.id, learner: learner(pad) };
                    learnStep();
                } else if (action === "skip") {
                    learning?.learner.skip();
                    if (learning) learnStep();
                } else if (action === "cancel") {
                    learning = undefined;
                    ui.learning.textContent = "";
                } else if (action === "forget") {
                    if (!pad) throw new Error("No controller in that slot.");
                    delete learned[pad.id];
                    saveLearned(learned);
                } else {
                    throw new Error("Unknown learning action.");
                }
                showPads();
            },
            calibrate({ action, point }) {
                if (action === "start" || action === "auto") startCalibration(action);
                else if (Object.hasOwn(calibrationAction, action)) sendCalibration(action, point ?? [0, 0]);
                else throw new Error("Unknown calibration action.");
            },
            calibrationPicture() {
                const picture = ui["mark-picture"];
                if (calibration.stage !== "mark_ready" || !picture.width) return null;
                const pixels = picture.getContext("2d").getImageData(0, 0, picture.width, picture.height).data;
                return { width: picture.width, height: picture.height, rgba: encode(new Uint8Array(pixels.buffer)) };
            },
            exportStorage: () => ui.export.click(),
            importStorage: () => ui.import.click(),
            saveReport: () => ui.report.click(),
            saveRecording: () => ui.record.click(),
            capture: () => ui.capture.click(),
            inputs: () => lastInputs,
            // The Rune page draws this panel instead (the embedded page only).
            htmlPanel({ name, shown }) {
                if (name === "phone" && embedded) phones.panelShown(!!shown);
            },
        };
    }

    for (const surface of [ui.screen, ui["gpu-screen"]]) {
        for (const type of ["pointerdown", "pointerup", "pointermove"]) {
            surface.addEventListener(type, event => {
                if (surface === activeScreen()) handlePointer(type, event);
            });
        }
        surface.addEventListener("pointerleave", () => { cursor = undefined; if (calibration.stage === "mark_ready") drawCalibration(); sample(); });
        surface.addEventListener("contextmenu", event => event.preventDefault());
    }
}

if (typeof document !== "undefined") {
    main().catch(error => {
        document.getElementById("status").textContent = error.message;
        toParent({ type: "failed", message: error.message });
    });
}
