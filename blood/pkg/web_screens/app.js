// The screens of blood/pkg/web_screens on the page's canvas: the browser's half of what they need. shell.mjs loads
// this file as it loads the Rust version's, and both have the same functions. The page is asked through
// `globalThis.rewiindShell`.
import { openWebgpu, webgpuImports } from "./webgpu-imports.mjs";

// The places of `Call` in main.blood.
const [SETTLED, OPEN, FIT, INPUT, TURN, TOGGLE, NAVIGATE, PADS, STATS, SHORTCUT, SAY, REFRESH, KEY, MOVE, LEAVE, PRESS, OTHER, ROLL, SYSTEM, FOCUS, PLAY] = Array(21).keys();
const FLAG_OPEN = 1, FLAG_CONTROL = 2, FLAG_SOUND = 4, MAIN_SCREEN = 4;
const near = name => new URL(name, import.meta.url).href;
const encoder = new TextEncoder(), decoder = new TextDecoder();

// ---- The page around the screens -----------------------------------------------------------------------------------

/** A page can return raw pixels as well as JSON. Never stringify a full cover. */
function askPage(name, arg) {
    const page = globalThis.rewiindShell;
    if (typeof page?.[name] !== "function") return JSON.stringify({ error: `The page has no ${name}.` });
    try {
        const result = page[name](arg === "" ? undefined : JSON.parse(arg));
        if (result instanceof Uint8Array) return result;
        return result === undefined ? "" : JSON.stringify(result);
    } catch (error) {
        return JSON.stringify({ error: String(error?.message ?? error) });
    }
}

// ---- Letters -------------------------------------------------------------------------------------------------------

// A canvas of the page measures and draws them, in the font of the screens and the system's for what it lacks.
const pen = { context: undefined, px: 0, sizes: [], sizeAt: new Map(), glyphs: [], glyphAt: new Map() };
const segments = new Intl.Segmenter(undefined, { granularity: "grapheme" });

function place(map, list, key) {
    let at = map.get(key);
    if (at === undefined) {
        at = list.push(key) - 1;
        map.set(key, at);
    }
    return at;
}

function useSize(px) {
    pen.context ??= new OffscreenCanvas(256, 256).getContext("2d", { willReadFrequently: true });
    if (pen.px !== px) pen.context.font = `500 ${px}px "ReWiind Inter", system-ui, sans-serif`;
    pen.px = px;
    return pen.context;
}

/** The letters of `text` with the place of each, and the line's width, ascent, descent and height of capitals. */
function shape(px, text) {
    const c = useSize(px), all = [];
    for (const { segment, index } of segments.segment(text)) {
        all.push([place(pen.glyphAt, pen.glyphs, segment), c.measureText(text.slice(0, index + segment.length)).width - c.measureText(segment).width]);
    }
    const height = c.measureText("H");
    return { font: place(pen.sizeAt, pen.sizes, px), all, line: [c.measureText(text).width, height.fontBoundingBoxAscent, height.fontBoundingBoxDescent, height.actualBoundingBoxAscent] };
}

/** One letter whose pen stands `phase` of a pixel to the right: where it covers what, a byte a pixel. */
function drawLetter(font, glyph, phase, room) {
    const text = pen.glyphs[glyph];
    let c = useSize(pen.sizes[font]);
    const m = c.measureText(text);
    const left = Math.floor(phase - m.actualBoundingBoxLeft) - 1, right = Math.ceil(phase + m.actualBoundingBoxRight) + 1;
    const up = Math.ceil(m.actualBoundingBoxAscent) + 1, w = right - left, h = up + Math.ceil(m.actualBoundingBoxDescent) + 1;
    if (w <= 2 || h <= 2) return { size: 0 };
    if (w * h > room) return { size: w * h };
    if (w > c.canvas.width || h > c.canvas.height) {
        c.canvas.width = Math.max(w, c.canvas.width);
        c.canvas.height = Math.max(h, c.canvas.height);
        pen.px = 0;
        c = useSize(pen.sizes[font]);
    }
    c.clearRect(0, 0, w, h);
    c.fillText(text, phase - left, up);
    const pixels = c.getImageData(0, 0, w, h).data, cover = new Uint8Array(w * h);
    for (let i = 0; i < cover.length; i++) cover[i] = pixels[i * 4 + 3];
    return { size: w * h, box: [left, -up, w, h], cover };
}

// ---- Sound --------------------------------------------------------------------------------------------------------

// Browsers allow it only after a press or a key, so the context is made with the first one.
const RATE = 48000;
const sound = { context: undefined, music: undefined, playing: new Set(), buffers: new Map(), end: 0, timer: 0 };

function wakeSound() {
    try {
        if (!sound.context) {
            const context = new AudioContext({ sampleRate: RATE, latencyHint: "interactive" });
            sound.music = context.createGain();
            sound.music.connect(context.destination);
            sound.context = context;
        }
        if (sound.context.state === "suspended" && !document.hidden) sound.context.resume().catch(() => {});
    } catch { /* no sound here */ }
}
for (const type of ["pointerup", "keydown", "touchend"]) {
    addEventListener(type, () => { if (navigator.userActivation?.isActive ?? true) wakeSound(); }, { capture: true, passive: true });
}
// A hidden page is quiet, and goes on where it was.
document.addEventListener("visibilitychange", () => {
    if (document.hidden) sound.context?.suspend().catch(() => {});
    else sound.context?.resume().catch(() => {});
});
const sounding = () => sound.context?.state === "running";

function soundBuffer(samples) {
    const made = sound.context.createBuffer(2, samples.length / 2, RATE);
    const left = made.getChannelData(0), right = made.getChannelData(1);
    for (let i = 0; i < left.length; i++) {
        left[i] = samples[2 * i];
        right[i] = samples[2 * i + 1];
    }
    return made;
}

function playSound(id, wait, level, ducks) {
    const { context, music, playing } = sound, made = sound.buffers.get(id);
    if (!sounding() || !made) return;
    const source = context.createBufferSource(), gain = context.createGain(), at = context.currentTime + wait;
    source.buffer = made;
    gain.gain.value = level;
    source.connect(gain).connect(context.destination);
    const entry = { source, gain };
    playing.add(entry);
    source.onended = () => { playing.delete(entry); gain.disconnect(); };
    source.start(at);
    if (!ducks) return;
    music.gain.cancelScheduledValues(at);
    music.gain.setTargetAtTime(0.55, at, 0.08);
    music.gain.setTargetAtTime(1, at + 0.6, 0.12);
}

function hushSounds() {
    if (!sound.context) return;
    const now = sound.context.currentTime;
    for (const { source, gain } of sound.playing) {
        gain.gain.setTargetAtTime(0, now, 0.004);
        source.stop(now + 0.03);
    }
}

function playMusic(samples) {
    if (!sounding()) return;
    const source = sound.context.createBufferSource();
    source.buffer = soundBuffer(samples);
    source.connect(sound.music);
    source.onended = () => source.disconnect();
    // After a gap it starts a little ahead again.
    const at = sound.end > sound.context.currentTime ? sound.end : sound.context.currentTime + 0.03;
    source.start(at);
    sound.end = at + source.buffer.duration;
}

// ---- The module ----------------------------------------------------------------------------------------------------

const own = { module: undefined, gpu: undefined, canvas: undefined, touch: undefined, call: undefined, inside: false, waiting: [], flags: 0, frame: 0, timer: 0, losses: 0, pressed: false };

/** A module with its imports over `gpu`. Nothing of it outlives the device. */
async function start(gpu) {
    let e, answer = new Uint8Array();
    // Pointers come as signed numbers, and the memory moves when it grows.
    const bytes = (at, length) => new Uint8Array(e.memory.buffer, at >>> 0, length >>> 0);
    const floats = (at, length) => new Float32Array(e.memory.buffer, at >>> 0, length >>> 0);
    const text = (at, length) => decoder.decode(bytes(at, length));
    const imports = {
        ...webgpuImports(gpu, () => e.memory, () => ({ rewiind_webgpu_settled: (...with_) => own.gpu === gpu && run(() => own.call(SETTLED, ...with_)) })),
        gpu: { warn: (at, length) => console.warn(text(at, length)), fail: (at, length) => { throw new Error(text(at, length)); }, complete() {} },
        letters: {
            shape(px, at, length, ids, places, room, line) {
                const made = shape(px, text(at, length)), view = new DataView(e.memory.buffer), count = Math.min(made.all.length, room);
                ids >>>= 0;
                places >>>= 0;
                for (let i = 0; i < count; i++) {
                    view.setUint32(ids + i * 8, made.font, true);
                    view.setUint32(ids + i * 8 + 4, made.all[i][0], true);
                    view.setFloat32(places + i * 8, made.all[i][1], true);
                    view.setFloat32(places + i * 8 + 4, 0, true);
                }
                floats(line, 4).set(made.line);
                return count;
            },
            draw(font, glyph, phase, cover, room, box) {
                const made = drawLetter(font, glyph, phase, room);
                if (made.cover) {
                    bytes(cover, made.size).set(made.cover);
                    new Int32Array(e.memory.buffer, box >>> 0, 4).set(made.box);
                }
                return made.size;
            },
        },
        sound: {
            ahead: () => sounding() ? Math.max(0, sound.end - sound.context.currentTime) : -1,
            load(id, at, count) {
                if (!sounding()) return 0;
                sound.buffers.set(id, soundBuffer(floats(at, count)));
                return 1;
            },
            play: (id, wait, level, ducks) => playSound(id, wait, level, ducks !== 0),
            hush: hushSounds,
            music: (at, count) => playMusic(floats(at, count)),
        },
        shell: {
            ask(name, nameLength, arg, argLength) {
                const result = askPage(text(name, nameLength), text(arg, argLength));
                answer = result instanceof Uint8Array ? result : encoder.encode(result);
                return answer.length;
            },
            kept(key, length) {
                let found = null;
                try { found = localStorage.getItem(text(key, length)); } catch { /* the browser keeps nothing */ }
                if (found === null) return -1;
                answer = encoder.encode(found);
                return answer.length;
            },
            answer: at => bytes(at, answer.length).set(answer),
            keep(key, keyLength, value, valueLength) {
                try { localStorage.setItem(text(key, keyLength), text(value, valueLength)); } catch { return 0; }
                return 1;
            },
            wall: () => Date.now(),
            east: ms => -new Date(ms).getTimezoneOffset(),
            turned,
        },
    };
    e = (await WebAssembly.instantiate(own.module, imports)).exports;
    e.__wasm_call_ctors?.();
    return {
        call: (kind, a = 0, b = 0, c = 0, d = 0) => e.screens_call(kind, a, b, c, d),
        // The text of the next call.
        write(line) {
            const sent = encoder.encode(line);
            bytes(e.screens_call(INPUT, sent.length, 0, 0, 0), sent.length).set(sent);
            return sent.length;
        },
    };
}

/** Calls into the module, or has the call wait: until there is one, or until the call that goes on has ended. */
function run(what) {
    if (own.inside || !own.call) {
        own.waiting.push(what);
        return undefined;
    }
    own.inside = true;
    try {
        return what();
    } catch (error) {
        // What it was about to keep is gone.
        console.error("The screens stopped:", error);
        lose();
        return undefined;
    } finally {
        own.inside = false;
        if (own.call && own.waiting.length) queueMicrotask(catchUp);
    }
}
function catchUp() {
    const waiting = own.waiting;
    own.waiting = [];
    for (const what of waiting) run(what);
}
/** Such a call, after which the picture may be another. */
const tell = (kind, ...with_) => { run(() => own.call(kind, ...with_)); wake(); };
const say = (kind, line, ...with_) => { run(() => own.call(kind, own.write(line), ...with_)); wake(); };

// ---- Time and the canvas -------------------------------------------------------------------------------------------

const turn = () => run(() => own.call(TURN, performance.now()));
/** Has the screens go on with the display's next picture. */
function wake() {
    own.frame ||= requestAnimationFrame(() => { own.frame = 0; turn(); });
}

// The image, its point, and its size, which is half the file's.
const HANDS = { point: ["pointer.png", 16, 3, 60, 84], select: ["select-lifted.png", 17.9, 3.4, 67, 94], press: ["pressed.png", 16, 3, 60, 84] };
function showHand() {
    const [name, x, y, w, h] = HANDS[own.pressed ? "press" : own.flags & FLAG_CONTROL ? "select" : "point"];
    // Browsers put their own arrow where so large a cursor would cross the window's edge. A picture stands in for it there.
    const [left, top] = own.mouse ? [own.mouse[0] - x, own.mouse[1] - y] : [0, 0];
    const crosses = !!own.mouse && (own.home || !!(own.flags & FLAG_OPEN)) && (left < 0 || top < 0 || left + w > innerWidth || top + h > innerHeight);
    if (crosses) Object.assign(own.edge.style, { backgroundImage: `url("${near(name)}")`, width: `${w}px`, height: `${h}px`, transform: `translate(${left}px, ${top}px)` });
    own.edge.style.display = crosses ? "block" : "none";
    const cursor = crosses ? "none" : `image-set(url("${near(name)}") 2x) ${x} ${y}, auto`;
    if (own.hand !== cursor) own.canvas.style.cursor = own.touch.style.cursor = cursor;
    own.hand = cursor;
}

function turned(next, flags, x, y, w, h) {
    own.flags = flags;
    clearTimeout(own.timer);
    if (next === 0) wake(); else if (next > 0) own.timer = setTimeout(wake, next);
    if (flags & FLAG_SOUND) sound.timer ||= setInterval(() => {
        run(() => {
            if (own.call(PLAY)) return;
            clearInterval(sound.timer);
            sound.timer = 0;
        });
    }, 100);
    // The rest of the canvas leaves presses to the game below it.
    const open = (flags & FLAG_OPEN) !== 0;
    own.canvas.style.pointerEvents = open ? "auto" : "none";
    own.touch.style.display = !open && w > 0 ? "block" : "none";
    Object.assign(own.touch.style, { left: `${x}px`, top: `${y}px`, width: `${w}px`, height: `${h}px` });
    showHand();
}

/** The canvas's size in points, and its pixels to a point. Fills the canvas's own size in. */
function measure() {
    const box = own.canvas.getBoundingClientRect(), scale = devicePixelRatio || 1;
    const size = [box.width, box.height].map(side => Math.max(1, Math.round(side * scale)));
    if (own.canvas.width !== size[0]) own.canvas.width = size[0];
    if (own.canvas.height !== size[1]) own.canvas.height = size[1];
    return [size[0] / scale, size[1] / scale, scale];
}

const dark = matchMedia("(prefers-color-scheme: dark)"), still = matchMedia("(prefers-reduced-motion: reduce)");
const system = () => (dark.matches ? 1 : 0) | (still.matches ? 2 : 0);

function listen() {
    const { canvas, touch } = own;
    const at = event => {
        const box = canvas.getBoundingClientRect();
        return [event.clientX - box.left, event.clientY - box.top];
    };
    // A browser also tells of a pointer that rests, when what is under it changed. That takes no light from the keys.
    let last, moved = false;
    document.addEventListener("pointermove", event => {
        const now = `${event.clientX},${event.clientY}`;
        moved = now !== last;
        last = now;
        if (!event.isTrusted) return;
        own.mouse = event.pointerType === "mouse" ? [event.clientX, event.clientY] : undefined;
        showHand();
    }, { capture: true, passive: true });
    document.documentElement.addEventListener("pointerleave", () => { own.mouse = undefined; showHand(); });
    for (const element of [canvas, touch]) {
        element.addEventListener("pointermove", event => { if (moved) tell(MOVE, ...at(event)); });
        element.addEventListener("pointerleave", () => tell(LEAVE));
        element.addEventListener("pointerdown", event => {
            if (event.button === 2 && own.home) {
                tell(MOVE, ...at(event));
                tell(OTHER);
            }
            if (event.button !== 0) return;
            // The hand of a Wii Remote is no pointer of the browser's.
            try { element.setPointerCapture(event.pointerId); } catch { /* it has none */ }
            own.pressed = true;
            tell(MOVE, ...at(event));
            tell(PRESS, 1);
        });
        const release = event => {
            if (!own.pressed || event.button > 0) return;
            own.pressed = false;
            tell(MOVE, ...at(event));
            tell(PRESS, 0);
        };
        element.addEventListener("pointerup", release);
        element.addEventListener("pointercancel", () => { own.pressed = false; tell(LEAVE); tell(PRESS, 0); });
        element.addEventListener("contextmenu", event => event.preventDefault());
        element.addEventListener("wheel", event => {
            event.preventDefault();
            tell(ROLL, -event.deltaY, event.deltaMode === 0 ? 1 : 0, performance.now(), -event.deltaX);
        }, { passive: false });
    }
    canvas.addEventListener("keydown", event => {
        const name = keyName(event);
        if (!name || event.ctrlKey || event.metaKey || event.altKey) return;
        if (run(() => own.call(KEY, own.write(name), event.repeat ? 1 : 0))) event.preventDefault();
        wake();
    });
    // The new size shows at once: a canvas is empty after it changed.
    const fit = () => {
        const size = measure();
        run(() => own.call(FIT, ...size));
        turn();
    };
    new ResizeObserver(fit).observe(canvas);
    addEventListener("resize", fit);
    if (own.home) for (const type of ["focus", "blur"]) addEventListener(type, () => tell(FOCUS, type === "focus" ? 1 : 0));
    for (const query of [dark, still]) query.addEventListener("change", () => tell(SYSTEM, system()));
}

const KEYS = { ArrowLeft: "left", ArrowRight: "right", ArrowUp: "up", ArrowDown: "down", Enter: "return", Escape: "escape", Backspace: "backspace", Tab: "tab", PageUp: "page_up", PageDown: "page_down", Home: "home", " ": "space" };
/** The names of keys in the bindings (crates/gui-rune/src/keys.rs). */
function keyName({ key, location }) {
    if (key === "Shift") return location === 2 ? "shift_right" : "shift_left";
    if (/^F([1-9]|1[0-2])$/.test(key)) return key.toLowerCase();
    return KEYS[key] ?? ([...key].length === 1 ? key.toLowerCase() : undefined);
}

// ---- The device ----------------------------------------------------------------------------------------------------

/** Another device beside the game's, for a canvas that the page shows through. */
async function openDevice() {
    const gpu = await openWebgpu(new OffscreenCanvas(1, 1));
    gpu.device.lost.then(() => { if (own.gpu === gpu) lose(); });
    return gpu;
}

async function show(gpu) {
    const wasOpen = (own.flags & FLAG_OPEN) !== 0;
    gpu.context = own.canvas.getContext("webgpu");
    if (!gpu.context) throw new Error("The canvas has no WebGPU context");
    gpu.context.configure({ device: gpu.device, format: gpu.format, alphaMode: "premultiplied", usage: 0x10 });
    const made = await start(gpu);
    // The new module numbers its sounds from the start.
    sound.buffers.clear();
    if (!made.call(OPEN, ...measure(), system() | (own.home ? MAIN_SCREEN : 0))) throw new Error("There are no letters");
    Object.assign(own, { gpu, call: made.call, write: made.write, flags: 0 });
    if (wasOpen && !own.home) tell(TOGGLE);
    catchUp();
    wake();
}

/** The device or the module is gone. A game has its own and goes on. Tries again, and then leaves it to the page. */
async function lose() {
    const gpu = own.gpu;
    if (!gpu) return;
    own.gpu = own.call = undefined;
    cancelAnimationFrame(own.frame);
    clearTimeout(own.timer);
    clearInterval(sound.timer);
    own.frame = sound.timer = 0;
    gpu.device.destroy();
    try {
        if (++own.losses > 3) throw new Error("The screens stopped too often");
        await show(await openDevice());
    } catch (error) {
        console.warn("The screens are the page's own from here:", error);
        own.waiting = [];
        globalThis.rewiindShell?.lost?.();
    }
}

// ---- What the page calls -------------------------------------------------------------------------------------------

/** Loads everything. Fails where the browser gives no device, and then the page keeps its own menu. */
export default async function load({ module_or_path }) {
    const font = new FontFace("ReWiind Inter", `url("${near("Inter-Medium.ttf")}")`, { weight: "500" });
    const [gpu, module] = await Promise.all([openDevice(), WebAssembly.compileStreaming(fetch(module_or_path)), font.load().then(face => document.fonts.add(face))]);
    Object.assign(own, { gpu, module });
}

/** HOME, notices and figures on the canvas `id` over a game. */
export async function start_game(id) {
    own.canvas = document.getElementById(id);
    own.canvas.tabIndex = -1;
    own.canvas.style.touchAction = "none";
    own.touch = document.createElement("div");
    own.touch.style.cssText = "position:absolute;display:none;pointer-events:auto;touch-action:none";
    own.canvas.after(own.touch);
    await begin();
}

/** The main screen, over the whole window. */
export async function start_home() {
    own.home = true;
    own.canvas = document.createElement("canvas");
    own.canvas.tabIndex = 0;
    own.canvas.style.cssText = "position:fixed;inset:0;width:100%;height:100%;z-index:1;outline:none;touch-action:none";
    document.body.append(own.canvas);
    own.touch = document.createElement("div");
    await begin();
    own.canvas.focus({ preventScroll: true });
}

async function begin() {
    own.edge = document.createElement("div");
    own.edge.style.cssText = "position:fixed;left:0;top:0;display:none;pointer-events:none;z-index:1;background-size:100% 100%";
    own.canvas.after(own.edge);
    try {
        await show(own.gpu);
        listen();
    } catch (error) {
        console.warn("The screens are the page's own:", error);
        globalThis.rewiindShell?.lost?.();
    }
}

export const game_home = () => tell(TOGGLE);
export const game_navigate = step => say(NAVIGATE, step);
export const game_pads = samples => say(PADS, samples, performance.now());
export const game_stats = figures => say(STATS, figures, performance.now());
export const game_key_name = name => say(SHORTCUT, name);
export const game_status = line => say(SAY, line);
export const game_refresh = () => tell(REFRESH);
