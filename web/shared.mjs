export const WAKE = 0;
export const INPUT_SEQUENCE = 1;
export const PAUSED = 2;
export const AUDIO_ACTIVE = 3;
export const AUDIO_FILL = 4;
export const AUDIO_VOLUME = 5;
export const AUDIO_MUTE = 6;
export const AUDIO_EPOCH = 7;
export const AUDIO_START = 8;
// Motors the guest turns on: bits 0-3 GameCube ports 1-4, bits 4-7 Wii Remotes 1-4.
export const RUMBLE = 9;
export const REFRESH_US = 10;
export const ADVANCE_US = 11;
export const PERIOD_US = 12;
// Real Remotes for the page's menus, four words per player slot: flags (1 connected, 2 pointer
// seen), core buttons, pointer x and y in millionths of the picture (the worker writes them).
export const REAL_REMOTES = 13;
export const REAL_REMOTE_WORDS = 4;
// Goes up once the worker has done what it does when the page closes.
export const LEFT = REAL_REMOTES + 4 * REAL_REMOTE_WORDS;
export const CONTROL_WORDS = LEFT + 1;
// Spec 06 section 7.1: GameCube ports 1-4, then Wii Remotes 1-4.
export const INPUT_ENTRY_BYTES = 53;
export const INPUT_BYTES = 8 * INPUT_ENTRY_BYTES;

export const AUDIO_SLOTS = 4096;
// One slot contains a sequence stamp, rate and eight packed guest pairs.
export const BLOCK_WORDS = 10;
export const AUDIO_WORDS = 1 + AUDIO_SLOTS * BLOCK_WORDS;

// Each step of a start with the time of day, for the browser's console. The last one tells where a start hangs.
export const startStep = name => console.info(`Start ${new Date().toISOString().slice(11, 23)}: ${name}`);

// Track the display's refresh period from animation-frame intervals in ms, at
// any rate from 30 to 240 Hz. Intervals near the estimate refine it and raise
// the score; a late callback is a poor signal for a rate change, so another
// interval lowers the score first and replaces the estimate only at zero.
export function refreshTrack(state, interval) {
    const { period = 0, score = 0 } = state ?? {};
    const usable = interval >= 4 && interval <= 34;
    if (usable && period && Math.abs(interval - period) <= period * 0.12) {
        return { period: period + (interval - period) / 8, score: Math.min(score + 1, 8) };
    }
    if (score > 0) return { period, score: score - 1 };
    return { period: usable ? interval : 0, score: 0 };
}

// Where after an animation frame a show can miss the next refresh, in
// microseconds: shows within it landed a refresh late (Chrome, WebGPU,
// Apple M4 Pro). Margin is the tracked phase's distance from the zone.
export const SHOW_ZONE = { start: 0, end: 6000, margin: 1000 };

function signedPhase(value, period) {
    const phase = ((value % period) + period) % period;
    return phase >= period / 2 ? phase - period : phase;
}

// A show near the compositor's deadline can wait another refresh. Track the
// phase of shows without the advance (it drifts slowly, 59.94 fields against
// a 60 or 120 Hz display), then shorten future pacing sleeps so shows land
// just before the deadline zone, and release the advance at once when the
// phase is past it: one late field per drift cycle. Never hold a completed
// field. Timestamps are absolute microseconds modulo 2^32, period in µs.
export function showAdvance(state, refresh, period, shown, previous, zone = SHOW_ZONE) {
    const age = (shown - refresh) | 0;
    const advance = zone.end - zone.start + 2 * zone.margin;
    if (!refresh || !period || age < 0 || age >= 2 * period + 2000
        || advance >= period - (zone.end - zone.start) - zone.margin) {
        state.phase = undefined;
        return Math.max(0, previous - 650);
    }
    const raw = signedPhase(age + previous - zone.start, period);
    // One late show moves the tracked phase by at most 250 µs.
    state.phase = state.phase === undefined ? raw
        : signedPhase(state.phase + Math.max(-250, Math.min(250, signedPhase(raw - state.phase, period) / 8)), period);
    const phase = state.phase;
    const armed = previous > 0;
    const low = armed ? -3 * zone.margin : -zone.margin;
    const high = armed ? zone.end - zone.start + zone.margin : (zone.end - zone.start) / 2;
    const goal = phase >= low && phase <= high ? advance : 0;
    return goal ? Math.min(previous + 1000, goal) : 0;
}

export function wake(control) {
    Atomics.add(control, WAKE, 1);
    Atomics.notify(control, WAKE);
}

export function writeAudio(ring, rate, samples) {
    const next = Atomics.load(ring, 0);
    const slot = 1 + (next & (AUDIO_SLOTS - 1)) * BLOCK_WORDS;
    Atomics.store(ring, slot, ~(next + 1));
    Atomics.store(ring, slot + 1, rate);
    for (let i = 0; i < 8; i++) {
        Atomics.store(ring, slot + 2 + i, (samples[2 * i] & 65535) | (samples[2 * i + 1] << 16));
    }
    Atomics.store(ring, slot, next + 1);
    Atomics.store(ring, 0, next + 1);
}


export function playPreset(settings) {
    const fast = typeof settings.fast === "string" ? settings.fast.split(",") : settings.fast;
    return settings.play === true
        || (Array.isArray(fast) && fast.some(name => typeof name === "string" && name.trim() === "play"));
}

export function progressiveScan(build, settings) {
    const { hardware } = machineSettings(build, settings);
    const play = playPreset(settings);
    return (hardware?.cable_type ?? Number(play)) === 1
        && (hardware?.progressive ?? play) === true;
}

export const exactOptions = { play: false, fast: false, fast_dsp_quantum: undefined };

export function configuredMode(build, settings) {
    if (playPreset(settings)) return "play";
    if (build.fastFloat || ("fast" in settings && settings.fast !== false)) return "custom";
    return "exact";
}

export function machineSettings(build, { progressive_scan, ...settings }) {
    if (typeof progressive_scan !== "boolean") return settings;
    const hardware = displayHardware(build, settings);
    if (!Object.hasOwn(hardware, "progressive")) hardware.progressive = progressive_scan;
    if (progressive_scan && !Object.hasOwn(hardware, "cable_type")) hardware.cable_type = 1;
    return { ...settings, hardware };
}

function displayHardware(build, settings) {
    return { ...(settings.hardware ?? { video_mode: Number(build.pal === true) }) };
}

export function setProgressiveScan(build, settings, checked) {
    const hardware = displayHardware(build, machineSettings(build, settings));
    hardware.progressive = checked;
    if (checked) hardware.cable_type = 1;
    settings.hardware = hardware;
    delete settings.progressive_scan;
}

export function checkFeatures() {
    if (!crossOriginIsolated || typeof SharedArrayBuffer !== "function") {
        throw new Error("Cross-origin isolation is required. Use rewiind serve or send COOP same-origin and COEP require-corp.");
    }
    const prefix = [0, 97, 115, 109, 1, 0, 0, 0, 1, 4, 1, 96, 0, 0, 3, 2, 1, 0, 5, 3, 1, 0, 1];
    const validates = (body, extra = []) => {
        const code = [0, ...body, 11];
        return WebAssembly.validate(new Uint8Array([...prefix, ...extra, 10, code.length + 2, 1, code.length, ...code]));
    };
    if (typeof WebAssembly.compileStreaming !== "function") throw new Error("Streaming WebAssembly compilation is required.");
    if (!validates([65, 0, 192, 26])) throw new Error("WebAssembly sign extension is required.");
    if (!validates([67, 0, 0, 0, 0, 252, 0, 26])) throw new Error("WebAssembly non-trapping float-to-integer conversion is required.");
    // Export a mutable i32 global. Private mutable globals predate the feature.
    if (!validates([], [6, 6, 1, 127, 1, 65, 0, 11, 7, 5, 1, 1, 103, 3, 0])) throw new Error("WebAssembly mutable globals are required.");
    // A type index in blocktype requires multivalue support.
    if (!validates([2, 0, 11])) throw new Error("WebAssembly multivalue is required.");
    if (!validates([18, 0])) throw new Error("WebAssembly tail calls are required.");
    if (!validates([65, 0, 253, 15, 26])) throw new Error("WebAssembly SIMD128 is required.");
    if (!validates([65, 0, 65, 0, 65, 0, 252, 10, 0, 0])) throw new Error("WebAssembly bulk memory is required.");
}

// Per-disc settings the page keeps for itself (spec 06 section 7); the machine never sees them.
export const pageSettings = ["remote_extensions", "swing_strength"];

// Remote 1-4 extension setting, "none" or "nunchuk"; an absent number means Nunchuk (7.3).
export function remoteExtensions(settings) {
    const saved = settings.remote_extensions;
    return [1, 2, 3, 4].map(number => saved?.[number] === "none" ? "none" : "nunchuk");
}

// In Firefox a worker that makes another one can stand still for good, so the page makes the workers that the machine's worker needs.
// The first message goes with the request, since it can hold shared memory or a module. Later ones go by a port, so that a game that
// waits for its disc doesn't wait for a busy page. Answers come through the page.

/** In the machine's worker: stands for a worker of its own. */
export class PageWorker {
    static #all = new Map();
    static #last = 0;
    #id = ++PageWorker.#last;
    #file;
    #asked = false;
    #port;

    constructor(file) {
        this.#file = file;
        PageWorker.#all.set(this.#id, this);
    }

    postMessage(message) {
        if (!this.#asked) {
            this.#asked = true;
            postMessage({ type: "page-worker", id: this.#id, file: this.#file, message });
            return;
        }
        if (!this.#port) {
            const { port1, port2 } = new MessageChannel();
            this.#port = port1;
            postMessage({ type: "page-worker", id: this.#id, port: port2 }, [port2]);
        }
        this.#port.postMessage(message);
    }

    terminate() {
        if (!PageWorker.#all.delete(this.#id)) return;
        this.#port?.close();
        postMessage({ type: "page-worker", id: this.#id, end: true });
    }

    /** What the page says of one of them. */
    static hear({ id, event, data }) {
        PageWorker.#all.get(id)?.[event]?.({ data, message: data, preventDefault() {} });
    }
}

/** In the page: takes what the `PageWorker`s of the machine's worker ask for. */
export function pageWorkers(machine) {
    const all = new Map();
    return ({ id, file, message, port, end }) => {
        if (end) {
            all.get(id)?.terminate();
            all.delete(id);
        } else if (port) {
            all.get(id)?.postMessage({ port }, [port]);
        } else {
            const own = new Worker(new URL(file, import.meta.url), { type: "module" });
            const tell = (event, data) => machine.postMessage({ type: "page-worker", id, event, data });
            own.onmessage = ({ data }) => tell("onmessage", data);
            own.onmessageerror = () => tell("onmessageerror");
            own.onerror = event => {
                event.preventDefault?.();
                tell("onerror", event.message);
            };
            all.set(id, own);
            own.postMessage(message);
        }
    };
}
