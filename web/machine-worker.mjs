import { joinPackets } from "./together-link.mjs";
import { homeTitle, siteScope, writeHandover } from "./handover.mjs";
import {
    APPLY_DISPLAY, PAUSE_DISPLAY, PREPARE_DISPLAY, PREPARE_START, RESET, GraphicsFailure, graphicsRing,
} from "./graphics-ring.mjs";
import {
    combineDisplayEdits, displayIdentity, readGlobalDisplay, resolveDisplay, writeGlobalDisplay,
} from "./display-settings.mjs";
import { CodeLoader, markOf } from "./code-loader.mjs";
import { PackLoader } from "./packs.mjs";
import { DiscCache, SLOW_MS } from "./disc-cache.mjs";
import { FieldSchedule } from "./field-schedule.mjs";
import { HID_REPORT, hidRing } from "./hid-ring.mjs";
import { DiscError, instantiate } from "./machine.mjs";
import { openStorage, temporaryStorage } from "./storage.mjs";
import {
    ADVANCE_US, AUDIO_ACTIVE, AUDIO_EPOCH, AUDIO_FILL, AUDIO_START, INPUT_ENTRY_BYTES, INPUT_SEQUENCE, LEFT, PAUSED,
    REAL_REMOTES, REAL_REMOTE_WORDS, RUMBLE, WAKE,
    PageWorker, exactOptions, machineSettings, pageSettings, playPreset, remoteExtensions, startStep, writeAudio,
} from "./shared.mjs";

let control, input, audio, storage, build, current, source, options, lastRun;
let hidIn, hidOut;
// Packets from the other sides of a session of several players, which the page puts there.
let packetsIn;
const packet = new Uint8Array(1400);
let settings = {}, scope, site, titleId, leaving = false;
const modules = new Map();
const warmed = new Set();
const failedModules = new Set();
const decoder = new TextDecoder();
const encoder = new TextEncoder();
let graphics, graphicsStopped;
// Save states (spec 06e): slots 1-3, and the resume state of a tile launch (`autoResume`
// saves it on leaving; `resumeWanted` loads it, or a kept place, once after the first start).
const STATE_SLOTS = 3;
// The stored resume state stays until a newer one, a refused one's kept copy or a fresh boot that
// runs takes its place.
let autoResume = false, resumeWanted = false, resumeWriter, pendingResume, discardResume = false, resumeNotice;
const queued = [];
const reader = new FileReaderSync();
const reportError = error => postMessage({ type: "error", message: String(error.message ?? error) });

let outstandingField = false;
function present(run) {
    if (outstandingField || !run.pendingField || Atomics.load(control, PAUSED) !== 0) return;
    const field = run.pendingField;
    run.pendingField = undefined;
    outstandingField = true;
    if (!run.firstFrame) {
        run.firstFrame = performance.now() - run.started;
        startStep("first picture");
        postMessage({ type: "first-frame", ms: run.firstFrame });
    }
    // Keep the last raw interlaced field while waiting for the page to paint.
    if (field.previous) postMessage(field);
    else postMessage(field, [field.rgb.buffer]);
}

// Each synchronous read is a round trip to the browser process, and the machine mostly reads
// the disc sequentially in 16 KiB pieces. Reads smaller than a block go through one aligned
// block read ahead per file.
const READ_AHEAD = 1024 * 1024;

function filesFor(files) {
    const paths = new Map(files.map(({ path }, index) => [path, index]));
    const blocks = new Map();
    const readRange = (file, start, end) => new Uint8Array(reader.readAsArrayBuffer(file.slice(start, end)));
    return {
        open: name => paths.get(name) ?? -1,
        size: id => files[id].file.size,
        read(id, offset, output) {
            const { file } = files[id];
            if (offset + output.length > file.size) return false;
            if (output.length >= READ_AHEAD) {
                output.set(readRange(file, offset, offset + output.length));
                return true;
            }
            while (output.length) {
                let block = blocks.get(id);
                if (!block || offset < block.start || offset >= block.start + block.bytes.length) {
                    const start = offset - offset % READ_AHEAD;
                    block = { start, bytes: readRange(file, start, Math.min(start + READ_AHEAD, file.size)) };
                    blocks.set(id, block);
                }
                const count = Math.min(output.length, block.start + block.bytes.length - offset);
                output.set(block.bytes.subarray(offset - block.start, offset - block.start + count));
                offset += count;
                output = output.subarray(count);
            }
            return true;
        },
    };
}

function servedDisc(disc) {
    const worker = new PageWorker("./disc-reader.mjs");
    const failed = message => new DiscError(`Could not read from the served disc. ${message}`);
    const waiting = slow => postMessage({ type: "served-disc-waiting", slow });
    const cache = new DiscCache(disc, message => worker.postMessage(message), waiting);
    // Fetch the boot header before the machine can block on synchronous reads.
    const ready = new Promise((resolve, reject) => {
        let told = false;
        const slow = setTimeout(() => waiting(told = true), SLOW_MS);
        worker.onmessage = ({ data }) => {
            clearTimeout(slow);
            if (told) waiting(false);
            if (data.message === undefined) resolve();
            else reject(failed(data.message));
        };
        worker.onerror = () => {
            clearTimeout(slow);
            reject(new DiscError("Could not start the served disc reader."));
        };
    });
    cache.start();
    return {
        disc,
        ready,
        stats: () => ({ ...cache.stats }),
        close: () => worker.terminate(),
        open: name => name === "" ? 0 : -1,
        size: () => disc.length,
        read(_id, offset, output) {
            try {
                return cache.read(offset, output);
            } catch (error) {
                throw failed(error.message);
            }
        },
    };
}

function runError(error) {
    if (source?.disc && error instanceof DiscError) {
        source.close();
        source = undefined;
        postMessage({ type: "served-disc-error", message: String(error.message ?? error) });
    } else {
        reportError(error);
    }
}

async function moduleStore() {
    return new Promise((resolve, reject) => {
        const req = indexedDB.open("rewiind-modules", 1);
        req.onupgradeneeded = () => req.result.createObjectStore("modules");
        req.onsuccess = () => resolve(req.result);
        req.onerror = () => reject(req.error);
    });
}

async function compile(key, file, retry) {
    const started = performance.now();
    let db;
    let module;
    try {
        db = await moduleStore();
        module = await new Promise((resolve, reject) => {
            const req = db.transaction("modules").objectStore("modules").get(key);
            req.onsuccess = () => resolve(req.result);
            req.onerror = () => reject(req.error);
        });
    } catch {
        // Some browsers disallow caching compiled modules.
    }
    try {
        const cached = module instanceof WebAssembly.Module;
        let transferBytes = 0;
        if (!cached) {
            const url = new URL(`${file}?v=${key}`, self.location.href);
            // A failed compile can leave a bad response in the HTTP cache.
            const response = await fetch(url, { cache: retry ? "reload" : "default" });
            if (!response.ok) throw new Error(`Wasm download returned HTTP ${response.status}`);
            transferBytes = Number(response.headers.get("content-length")) || 0;
            postMessage({ type: "preparing", bytes: transferBytes });
            module = await WebAssembly.compileStreaming(response);
            if (db) {
                try {
                    db.transaction("modules", "readwrite").objectStore("modules").put(module, key);
                } catch {
                    // Compile normally when WebAssembly.Module cannot be cloned.
                }
            }
        }
        return { module, compileMs: performance.now() - started, transferBytes, cached };
    } finally {
        db?.close();
    }
}

const hasPlay = () => build.playStart || build.playModule;
// A game that was built in the browser has no other build. A small game has all its code in the first file.
const hasStart = settings => build.playStart && (settings.play === true || build.play);
const startsSmall = settings => hasStart(settings) && build.playCode;
const hasPacks = settings => hasStart(settings) && build.playPacks;

function fileFor(settings) {
    // Sites of earlier versions have one file for Play.
    return hasStart(settings) ? [build.playStart, "rewiind-game-play-start.wasm"]
        : build.playModule && settings.play === true ? [build.playModule, "rewiind-game-play.wasm"]
        : [build.module, "rewiind-game.wasm"];
}

function moduleFor(settings) {
    const [key, file] = fileFor(settings);
    if (!modules.has(key)) {
        const promise = compile(key, file, failedModules.has(key));
        modules.set(key, promise);
        promise.catch(() => {
            failedModules.add(key);
            modules.delete(key);
        });
    }
    return modules.get(key);
}

// The second file of a Play build, which has all code: got and compiled while the game runs with the first.
const codeLoader = new CodeLoader(() => new PageWorker("./code-worker.mjs"));
const CODE_LATE_MS = 15_000;
const codeAddress = () => new URL(`rewiind-game-play-code.wasm?v=${build.playCode}`, self.location.href).href;
let bringing = false;

/** Gets all code for the run that goes on meanwhile. It is for the run that is there then: this keeps no stopped one. */
async function bringCode(first) {
    if (bringing) return;
    bringing = true;
    let told = false;
    const late = setTimeout(() => {
        if (!current?.small || current.complete) return;
        told = true;
        postMessage({ type: "notice", message: "The rest of the game's code is still on its way, so the game runs slowly for now." });
    }, CODE_LATE_MS);
    try {
        await codeLoader.get(codeAddress(), first);
        if (current && await putCode(current) && told) postMessage({ type: "notice", message: "All of the game's code is here now." });
    } catch (error) {
        codeFailed(error);
    } finally {
        clearTimeout(late);
        bringing = false;
    }
}

/** Puts all code, if it is here, in the place of what the run started with. Says whether it did. */
async function putCode(run) {
    const code = codeLoader.module;
    if (!run.small || run.complete || run.completing || !code) return false;
    run.completing = true;
    const started = performance.now();
    try {
        await run.machine.complete(code);
    } catch (error) {
        codeLoader.drop();
        throw error;
    } finally {
        run.completing = false;
    }
    run.complete = true;
    // The first file is large, and only a new start needs it again. The browser's own cache has it for that.
    modules.delete(build.playStart);
    if (!run.ended) postMessage({ type: "complete", ms: performance.now() - started });
    return true;
}

function codeFailed(error) {
    if (error.cancelled) return;
    console.warn("the game's code", error);
    // The first file may be the one that is not the site's any more, so a new start asks the server for both.
    if (error.otherBuild) forgetModule(build.playStart);
    if (current?.small && !current.complete) postMessage({
        type: "notice", message: `The rest of the game's code didn't load, so the game runs slowly. Reload the page to try again. ${error.message}`,
    });
}

// A large game has packs of its code in the place of the second file.
const packFolder = () => new URL("packs/", self.location.href).href;
const LATE = "Some of the game's code is still on its way, so the game runs slowly for now.";
let packs;

/** The packs of the build with this mark, or of any as long as no first file said which one it is. */
function openPacks(mark) {
    if (packs && (packs.failed || mark !== undefined && packs.mark !== undefined && packs.mark !== mark)) closePacks();
    packs ??= new PackLoader(() => new PageWorker("./pack-worker.mjs"), { folder: packFolder(), key: build.playPacks }, packNews);
    if (mark !== undefined) packs.belongTo(mark);
    return packs;
}

function closePacks() {
    packs?.close();
    packs = undefined;
}

function packNews({ late, failed, otherBuild }) {
    if (failed !== undefined) {
        console.warn("the game's code", failed);
        if (otherBuild) forgetModule(build.playStart);
        if (current?.packs) postMessage({
            type: "notice", message: `The rest of the game's code didn't load, so the game runs slowly. Reload the page to try again. ${failed}`,
        });
    } else if (current?.packs) postMessage({ type: "notice", message: late ? LATE : "The game's code is here now." });
}

/** Before a step: puts in what came, and asks for what the game got to. */
function exchangePacks(run) {
    const { arrived } = run.packs;
    if (run.brought < arrived.length) {
        const more = arrived.slice(run.brought);
        run.brought = arrived.length;
        try {
            run.machine.bring(more);
        } catch (error) {
            console.warn("the game's code", error);
        }
    }
    const wanted = run.machine.wanted();
    if (wanted.length) run.packs.want(wanted);
    // Once the game shows its first pictures, there is time for what it does not need yet.
    if (!run.goesAhead && !run.hurrying && run.machine.metric(3) > 0) {
        run.goesAhead = true;
        run.packs.goAhead();
    }
}

function forgetModule(key) {
    modules.delete(key);
    failedModules.add(key);
    moduleStore().then(db => {
        db.transaction("modules", "readwrite").objectStore("modules").delete(key);
        db.close();
    }).catch(() => {});
}

function storedSettings(saved = storage.settings) {
    if (build.play) return { ...saved, play: true };
    // A site can be republished without its Play binary. Do not apply a
    // persisted Play selection to an exact or standalone fast-float module.
    if (playPreset(saved)) return hasPlay() ? { ...saved, play: true } : { ...saved, ...exactOptions };
    return hasPlay() ? { play: !("fast" in saved), ...saved } : saved;
}

function reportSettings() {
    postMessage({ type: "settings", settings, persistent: !storage.temporary, canTransfer: !!storage.export });
}

function host(run) {
    return {
        graphics: graphics && {
            submit(kind, bytes) {
                if (kind === RESET && run.boot) {
                    run.boot.reset = bytes.slice();
                    return 0;
                }
                return graphics.submit(kind, bytes);
            },
            receive: bytes => graphics.receive(bytes),
        },
        meet: run.together && (session => meet(run, session)),
        get wii() { return run.options.capture ? undefined : storage?.wii; },
        get wiiRecords() { return run.options.capture ? undefined : storage?.wiiRecords; },
        get card() { return run.options.capture ? undefined : storage?.card; },
        input(index, output) {
            const offset = index * INPUT_ENTRY_BYTES;
            for (;;) {
                const sequence = Atomics.load(control, INPUT_SEQUENCE);
                if (sequence & 1) continue;
                const present = Atomics.load(input, offset);
                for (let i = 0; i < output.length; i++) output[i] = Atomics.load(input, offset + 1 + i);
                if (sequence === Atomics.load(control, INPUT_SEQUENCE)) return present;
            }
        },
        frame(width, height, flags, bytes, cycle) {
            if (run.pendingPolicy) {
                run.schedule.reset(run.pendingPolicy.frame_pacing);
                run.pendingField = undefined;
                run.pendingPolicy = undefined;
            }
            const rgb = bytes.slice();
            const field = { type: "field", width, height, flags, rgb };
            const previous = run.previousField;
            run.previousField = flags & 2 ? field : undefined;
            if (flags & 2) {
                if (!previous || !(previous.flags & 2) || !((previous.flags ^ flags) & 1)
                    || ((previous.flags ^ flags) & 4) || previous.width !== width || previous.height !== height) return;
                field.previous = previous.rgb;
            }
            run.schedule.push(field, cycle, run.coreHz);
        },
        audio(rate, samples) {
            if (run.hurrying) {
                if (run.sound === undefined && samples.every(sample => sample === 0)) return;
                run.sound ??= Atomics.load(audio, 0);
            }
            writeAudio(audio, rate, samples);
        },
        rumble(mask) {
            Atomics.store(control, RUMBLE, mask);
        },
        hidRead: output => hidIn?.read(output) ?? -1,
        hidWrite(device, id, data) {
            const payload = new Uint8Array(1 + data.length);
            payload[0] = id;
            payload.set(data, 1);
            return hidOut?.write(HID_REPORT, device, payload) ? 0 : 1;
        },
        send(kind, bytes) {
            if (kind === 9) {
                const [view, items] = JSON.parse(decoder.decode(bytes));
                // The others of a session would wait for ever: the page doesn't pause one, so it doesn't let it go on either.
                if (!run.together && run.calibration && !["closed", "saved"].includes(run.calibration.stage) && view.stage === "closed") {
                    Atomics.store(control, PAUSED, 1);
                }
                run.calibration = view;
                postMessage({ type: "calibration", view, items, observationInterval: 1 });
                return;
            }
            if (kind === 11) {
                const picture = bytes.slice();
                postMessage({ type: "mark-picture", picture }, [picture.buffer]);
                return 0;
            }
            if (kind === 10) {
                try {
                    storage.saveSettings({
                        ...storage.settings, pointer_calibrations: JSON.parse(decoder.decode(bytes)),
                    });
                    settings = storedSettings();
                    postMessage({ type: "calibration-settings", entries: settings.pointer_calibrations });
                    return 0;
                } catch {
                    return 1;
                }
            }
            if (kind === 8) {
                postMessage({ type: "banner", banner: decoder.decode(bytes) });
                return;
            }
            // The wasm ABI also uses kind 7 for a recording requested synchronously by the page.
            if (kind === 7 && !run.recording) {
                run.nextTitle = decoder.decode(bytes);
                return;
            }
            if (kind === 17) {
                const packets = bytes.slice();
                postMessage({ type: "packets", packets }, [packets.buffer]);
                return 0;
            }
            if (kind === 18) {
                const text = decoder.decode(bytes);
                if (text === run.together.told) return 0;
                const view = JSON.parse(run.together.told = text);
                if (view.apart && !run.together.apart) console.info("together: main memory is not the same everywhere. The graphics hardware may differ, so the game goes on.");
                run.together.apart = view.apart;
                postMessage({ type: "together", view });
                return 0;
            }
            if (kind === 16) {
                postMessage({ type: "states-status", status: decoder.decode(bytes) });
                return 0;
            }
            if (kind === 15) {
                receivedState(run, bytes);
                return 0;
            }
            if (kind === 5 || kind === 6) {
                // What a session saves is the host's, who says at its end whether it stays.
                if (run.together) run.together.saves.push([kind, bytes.slice()]);
                else if (run.boot) run.boot.writes.push([kind, bytes.slice()]);
                else {
                    stopRetrying(run);
                    storeGuest(kind, bytes);
                }
            }
            else {
                const data = bytes.slice();
                postMessage({ type: "capture", kind, data }, [data.buffer]);
            }
        },
    };
}

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const VIEW_MS = 250;

/** Hands the console the packets that came, and has it send its own. Gives where the session is (web/machine.mjs). */
function exchange(run, session) {
    const packets = [];
    for (;;) {
        const length = packetsIn.read(packet);
        if (length < 0) break;
        if (length > 5 && length <= packet.length) packets.push([packet[1], packet.slice(5, length)]);
    }
    const stage = session.exchange(packets.length ? joinPackets(packets) : undefined);
    const now = performance.now();
    if (now - run.together.viewed > VIEW_MS || stage !== run.together.stage) {
        run.together.viewed = now;
        run.together.stage = stage;
        session.view();
    }
    return stage;
}

/** Before the game: waits until the others are there with the host's saves, and the host begins. */
async function meet(run, session) {
    session.open();
    run.together.session = session;
    meeting = run;
    try {
        while (!run.together.cancelled) {
            const stage = exchange(run, session);
            if (stage === 3) return;
            if (stage === 4) throw new SessionEnded(JSON.parse(run.together.told ?? "{}").ended ?? "The session ended.");
            await sleep(5);
        }
        session.leave();
        throw new SessionEnded("");
    } finally {
        meeting = undefined;
    }
}
class SessionEnded extends Error {}
let meeting;

// At any time, also while `launch` waits for the others.
function together({ op, peer }) {
    const run = meeting ?? current;
    if (!run?.together) return;
    const { session } = run.together;
    if (op === "begin") session.begin();
    if (op === "lose") session.lose(peer);
    if (op === "leave") {
        run.together.cancelled = true;
        if (run === current) endSession(run, "");
    }
}

/** Ends a session's game. The page asks the host whether the progress stays. */
function endSession(run, reason) {
    try { run.together.session.leave(); run.machine.save(); } catch (error) { console.warn("session", error); }
    run.warmer?.terminate();
    run.ended = true;
    run.schedule.reset();
    if (current === run) current = undefined;
    finishedSession = run.together;
    postMessage({ type: "together-ended", reason, progress: run.together.host && run.together.saves.length > 0 });
}
let finishedSession;

/** The host's answer. Without one the progress stays. */
function keepSession(keep) {
    const saves = finishedSession?.host ? finishedSession.saves : [];
    finishedSession = undefined;
    if (!keep) return;
    for (const [kind, bytes] of saves) storeGuest(kind, bytes);
    commitProgress(true);
}

function receivedState(run, bytes) {
    const name = run.stateTarget;
    run.stateTarget = undefined;
    if (name === "resume") {
        try { resumeWriter?.write(bytes); } catch (error) {
            postMessage({ type: "notice", message: `Couldn't save your place. ${error.message}` });
        }
        return;
    }
    if (!name) return;
    const slot = name.slice(5);
    storage.writeState(name, bytes.slice())
        .then(() => reportStates(`Saved to slot ${slot}.`, Number(slot)))
        .catch(error => reportStates(`Couldn't save slot ${slot}: ${error.message}`));
}

// `saved` asks the page, which has the canvas, for the small picture of that slot's state.
async function reportStates(status, saved) {
    const slots = await storage.stateTimes(STATE_SLOTS).catch(() => []);
    const pictures = await Promise.all(slots.map((time, index) =>
        time === null ? null : storage.readPicture(index + 1, time)));
    postMessage({ type: "states", slots, pictures, status, saved });
}

async function keepPicture({ slot, time, bytes }) {
    try {
        await storage.writePicture(slot, time, bytes);
        await reportStates();
    } catch (error) {
        console.warn("state picture", error);
    }
}

// Keeps where the game was for the next tile launch (spec 06e section 5). The saves go first, and without them the place
// stays as it was: the game would go on believing that it had saved. A session has no such place, but what its host
// saved stays, also when the page closes on the question about it.
function saveResume(run) {
    if (run?.together) return stop(run);
    if (finishedSession) return keepSession(true);
    if (!run) return commitProgress(true);
    try {
        run.machine.save();
        if (!commitProgress(true) || !autoResume || resumeWanted || !resumeWriter) return;
        run.stateTarget = "resume";
        run.machine.saveStateNow();
    } catch (error) {
        console.warn("resume state", error);
    }
}

async function stateCommand({ op, slot }) {
    const run = current;
    if (op === "quit") return saveResume(run);
    if (run?.together) return reportStates("Save states don't work while you play together.");
    if (!run) return reportStates("Start the game first.");
    if (op === "save") {
        // The module saves at the end of the field: run the paused guest on to it.
        run.stateTarget = `slot-${slot}`;
        run.machine.saveState();
        for (let steps = 0; steps < 500 && run.stateTarget; steps++) run.machine.step();
        return;
    }
    if (op === "load") {
        try {
            const file = await storage.readState(`slot-${slot}`);
            if (!file) return reportStates(`Slot ${slot} is empty.`);
            load(run, file.bytes, false);
            return reportStates(`Loaded slot ${slot}.`);
        } catch (error) {
            return reportStates(`Couldn't load slot ${slot}: ${error.message}`);
        }
    }
    if (op === "fresh") {
        // A fresh boot, and then no resume state until the next quit.
        await start().catch(runError);
        if (current && current !== run) clearResume();
    }
}

// The guest's clock is the state's afterwards. Pacing goes on from there, else the game stands
// still for as long as it was played before, and the speed figure leaves the jump out.
function load(run, bytes, resume) {
    const before = run.machine.metric(0);
    run.machine.loadState(bytes, resume);
    const cycles = run.machine.metric(0);
    run.loadedCycles += cycles - before;
    run.anchor = performance.now() - 1000 * cycles / run.coreHz;
}

// Until a game draws or sounds, there is nothing to wait for. Many take seconds to get there.
const HURRY_SECONDS = 10;
function stopHurrying(run) {
    run.hurrying = false;
    const now = performance.now(), cycles = run.machine.metric(0);
    run.anchor = now - 1000 * cycles / run.coreHz;
    // The speed figure leaves out what this gained.
    run.loadedCycles += Math.max(0, cycles - run.loadedCycles - (now - run.begin) / 1000 * run.coreHz);
    Atomics.store(control, AUDIO_START, run.sound ?? Atomics.load(audio, 0));
    Atomics.add(control, AUDIO_EPOCH, 1);
}

function clearResume() {
    try { resumeWriter?.write(new Uint8Array()); } catch (error) { console.warn("resume state", error); }
}

// For the next page with this game: a browser can keep the one that is left, with this worker asleep.
function closeFiles() {
    current = undefined;
    resumeWriter?.close();
    storage?.close?.();
    resumeWriter = storage = undefined;
}

// The stored resume state could not be copied: nothing writes over it in this session.
function holdResume() {
    autoResume = false;
    resumeWriter?.close();
    resumeWriter = undefined;
}

// Makes a kept place of the stored resume state and then empties it. Whether nothing was lost.
async function setAside(bytes) {
    try {
        if (!await storage.keepPlace(bytes)) {
            // An unrecognized format may still be readable by a different build.
            holdResume();
            return "held";
        }
        clearResume();
        return "kept";
    } catch (error) {
        console.warn("resume state: not kept", error);
        holdResume();
        return "held";
    }
}

const setAsideStatus = { kept: " Your place is kept.", held: " Your last state is still saved." };

// The resume state of a tile launch, once: loaded, or kept beside it when the machine refuses it.
async function resumeOnce(run) {
    if (!resumeWanted) return;
    resumeWanted = false;
    const file = pendingResume;
    pendingResume = undefined;
    if (!file) return;
    // An earlier place was chosen: the resume state becomes one too.
    if (file.displaced) await setAside(file.displaced);
    if (!file.place) {
        // A state that crashes the game must not be loaded on its own at the next launch.
        try {
            await storage.markResume(file.id);
        } catch (error) {
            console.warn("resume state", error);
            holdResume();
            postMessage({ type: "states-status", status: `Couldn't resume, so the game started fresh.${setAsideStatus.held}` });
            return;
        }
    }
    try {
        load(run, file.bytes, true);
        startStep("place loaded");
        // Keep the state in memory only for a possible early graphics retry.
        if (run.canRetry) run.resumed = { bytes: file.bytes, id: file.id, place: file.place };
        postMessage({ type: "states-status", status: "Resumed where you left off." });
    } catch (error) {
        console.warn("resume state", error);
        const outcome = file.place ? "kept" : await setAside(file.bytes);
        // Told once the game is there to see: starting can take longer than the line stays.
        await start().then(() => postMessage({
            type: "states-status", status: `Couldn't resume, so the game started fresh.${setAsideStatus[outcome]}`,
        }), runError);
    }
}

function storeGuest(kind, bytes) {
    if (kind === 5) storage?.change(bytes);
    else storage?.setCard(bytes);
}

// A temporary storage failure should not stop the machine or make an export impossible.
// Explicit handovers still require a successful commit before closing this worker.
// Whether everything is stored.
let retrySaveAt = 0;
function commitProgress(force = false) {
    if (!force && retrySaveAt && performance.now() < retrySaveAt) return;
    try {
        storage?.commit();
        // Not while the page closes.
        if (!force) storage?.makeRoom?.();
        if (retrySaveAt) postMessage({ type: "notice", message: "Your progress has been saved." });
        retrySaveAt = 0;
        return true;
    } catch (error) {
        if (!retrySaveAt) postMessage({
            type: "notice", message: `Couldn't save progress. Free some space or export your saves before closing this page. ${error.message}`,
        });
        retrySaveAt = performance.now() + 5000;
    }
}

function prepareGraphics(kind, display) {
    if (!graphics) throw new Error("WebGPU is unavailable for this build and canvas.");
    const length = graphics.submit(kind, encoder.encode(JSON.stringify(display)));
    const reply = new Uint8Array(length);
    graphics.receive(reply);
    if (length !== 1 || reply[0] !== 0) throw new Error(decoder.decode(reply));
}

function stopRetrying(run) {
    run.canRetry = false;
    run.resumed = undefined;
}

function retrySoftware(failed) {
    // The run that failed before it showed anything had taken the resume state.
    if (failed?.resumed) {
        pendingResume = failed.resumed;
        stopRetrying(failed);
        resumeWanted = true;
    }
    options.capability = undefined;
    graphics = undefined;
    postMessage({ type: "notice", message: "WebGPU launch failed. Retrying with software rendering." });
    return start();
}

/** Gets the module of a new start while the old run goes on. If that fails, the old run stays, and the player reads why. */
async function canRestart(next = settings) {
    if (!current) return true;
    try {
        await moduleFor(next);
        return true;
    } catch (error) {
        postMessage({ type: "notice", message: `The game could not start again, so it goes on as before. Check your connection and try again. ${error.message}` });
        return false;
    }
}

async function start(nextFiles, nextOptions, nextDisc, edit) {
    try {
        await launch(nextFiles, nextOptions, nextDisc, edit);
    } catch (error) {
        // A device can fail during instantiation, preparation or RESET.
        if (!(error instanceof GraphicsFailure) || edit || current || !options?.capability) throw error;
        await retrySoftware();
    }
}

async function launch(nextFiles, nextOptions, nextDisc, edit) {
    if (leaving) return;
    clearTimeout(graphicsStopped);
    graphicsStopped = undefined;
    if (nextFiles || nextDisc) {
        if (current) stop(current);
        if (!nextDisc || source?.disc?.url !== nextDisc.url || source?.disc?.length !== nextDisc.length) {
            source?.close?.();
            source = nextDisc ? servedDisc(nextDisc) : filesFor(nextFiles);
        }
        options = nextOptions;
    }
    if (!source) return;
    if (current) {
        current.machine.save();
        storage?.commit();
    } else {
        // After a failed boot, saving corrected settings must wait for Start.
        // A stale run here would also trigger a restart on the settings edit.
        lastRun = undefined;
    }
    const identity = displayIdentity(build);
    const global = await readGlobalDisplay();
    const display = edit?.effective ?? resolveDisplay(global, settings, identity, options.capability).effective;
    const gpu = display.renderer === "gpu";
    if (options.together && !gpu) throw new Error("Playing together needs WebGPU.");
    const { together: wish } = options;
    const run = {
        options: { ...options, gpu }, canRetry: gpu && !edit && !current && !wish,
        together: wish && { host: wish.host, saves: [], viewed: 0, held: 0 },
        started: performance.now(), previousStats: 0, loadedCycles: 0, firstFrame: 0, paceWaitMs: 0,
        boot: { writes: [] },
    };
    run.schedule = new FieldSchedule(field => {
        run.pendingField = field;
        present(run);
    });
    run.schedule.reset(display.frame_pacing);
    const runSettings = options.capture && !options.captureSelected ? { ...settings, ...exactOptions } : settings;
    const emulationSettings = { ...runSettings };
    const pointer_calibrations = emulationSettings.pointer_calibrations;
    const remote_extensions = remoteExtensions(emulationSettings);
    for (const key of [...Object.keys(display), "pointer_calibrations", "display_overrides", "display_preferences_migrated", ...pageSettings]) {
        delete emulationSettings[key];
    }
    if (hasPacks(runSettings)) openPacks();
    else closePacks();
    startStep("waits for the code and the disc");
    const code = moduleFor(runSettings), disc = source.ready;
    code.then(() => startStep("code ready"), () => {});
    disc?.then(() => startStep("disc ready"), () => {});
    const [{ module, ...timing }] = await Promise.all([code, disc]);
    postMessage({ type: "compiled", ...timing });
    const { capability, console, unpaced, captureSelected, ...machineOptions } = run.options;
    run.machine = await instantiate(module, source, {
        render_scale: options.capture ? 1 : display.scale,
        ...machineOptions, pointer_calibrations, remote_extensions, settings: machineSettings(build, emulationSettings), live: true, site,
        card: !options.capture && console === "GameCube", display_aspect: false, together: wish,
        title_aspect: options.capture ? undefined : display.display_widescreen === "on",
    }, host(run));
    startStep("machine made");
    if (startsSmall(runSettings)) {
        run.small = true;
        if (options.capture) {
            // A capture has to run the same each time.
            await codeLoader.get(codeAddress(), markOf(module));
            await putCode(run);
        } else if (codeLoader.module) await putCode(run).catch(error => console.warn("the game's code", error));
        else bringCode(markOf(module));
    } else codeLoader.cancel();
    if (hasPacks(runSettings)) {
        run.packs = openPacks(markOf(module));
        run.brought = 0;
        if (options.capture) await run.packs.wantAll();
    }
    run.coreHz = run.machine.metric(4);
    // Everybody's console draws the same picture.
    const picture = wish && run.machine.picture();
    if (wish) Object.assign(display, { scale: picture.scale, display_widescreen: picture.wide ? "on" : "off", msaa: 1, anisotropy: 1, frame_pacing: "default" });
    if (gpu) {
        const image = options.capture ? { ...display, scale: 1, msaa: 1, anisotropy: 1, display_widescreen: "off", frame_pacing: "default" } : display;
        prepareGraphics(PREPARE_START, { ...image, hz: run.coreHz });
    }
    if (edit) await saveDisplay(identity, edit.edits);
    if (current) stop(current);
    if (gpu) {
        graphics.resetStats();
        graphics.submit(RESET, run.boot.reset);
    }
    for (const [kind, bytes] of run.boot.writes) storeGuest(kind, bytes);
    delete run.boot;
    outstandingField = false;
    Atomics.store(control, PAUSED, 0);
    Atomics.store(control, RUMBLE, 0);
    Atomics.store(control, AUDIO_START, Atomics.load(audio, 0));
    Atomics.add(control, AUDIO_EPOCH, 1);
    run.begin = run.anchor = performance.now();
    run.startMemoryBytes = run.machine.memoryBytes();
    current = lastRun = run;
    // It can have come since then.
    if (run.small && !run.complete) {
        if (codeLoader.module) putCode(run).catch(codeFailed);
        else bringCode(markOf(module));
    }
    const mode = ["exact", "play", "custom"][run.machine.metric(5)];
    run.align = mode === "play" && gpu && !options.unpaced && !options.capture;
    run.spin = display.pacing === "spin";
    // Guest pacing shows fields by the guest's clock from the first one on, which must not run ahead.
    run.hurrying = !wish && gpu && !options.unpaced && !options.capture && display.frame_pacing !== "guest";
    Atomics.store(control, ADVANCE_US, run.align && display.frame_pacing === "default" ? 0 : -1);
    startStep("runs");
    postMessage({ type: "running", mode, gpu, scale: options.capture ? 1 : display.scale, display });
    if (discardResume) {
        discardResume = false;
        clearResume();
    }
    if (resumeNotice) {
        postMessage({ type: "states-status", status: resumeNotice });
        resumeNotice = undefined;
    }
    if (!options.capture && !wish) await resumeOnce(run);
    schedule();
    if (mode === "play") warmLater(run, module, fileFor(runSettings)[0]);
}

// Let the active instance compile its hot code before filling in cold
// profile targets. Use guest progress so pauses and load speed do not
// advance the warm-up. This delay applies to every profiled Play build.
// Only such a one keeps its module for it.
function warmLater(run, module, key) {
    // With packs, the code of a profile may not be there.
    if (run.packs || warmed.has(key) || !run.machine.warms()) return;
    function trigger() {
        if (current !== run) return;
        if (run.machine.metric(3) < 2150 || run.small && !run.complete) {
            setTimeout(trigger, 100);
            return;
        }
        warmProfile(run, module, codeLoader.module, key);
    }
    setTimeout(trigger, 1000);
}

function warmProfile(run, module, code, key) {
    let worker;
    try {
        worker = new PageWorker("./warm-worker.mjs");
        const finish = () => {
            worker.terminate();
            run.warmer = undefined;
        };
        worker.onmessage = () => {
            warmed.add(key);
            finish();
        };
        worker.onmessageerror = finish;
        worker.onerror = event => {
            event.preventDefault();
            finish();
        };
        worker.postMessage({ module, code });
        run.warmer = worker;
    } catch {
        // Nested workers and cloning Wasm modules are optional.
        worker?.terminate();
    }
}

function stop(run) {
    if (run.together) {
        endSession(run, "");
        return keepSession(true);
    }
    run.ended = true;
    run.warmer?.terminate();
    run.machine.save();
    storage?.commit();
    run.schedule.reset();
    current = undefined;
}

async function saveDisplay(identity, edits) {
    if (identity) storage.saveSettings(combineDisplayEdits(storage.settings, identity, edits));
    else await writeGlobalDisplay(edits);
    settings = storedSettings();
    postMessage({ type: "display-settings", settings });
}

async function leave(title) {
    if (!site || leaving) return;
    leaving = true;
    try {
        if (finishedSession) keepSession(true);
        if (title === homeTitle) saveResume(current);
        if (current) stop(current);
        storage?.commit();
    } catch (error) {
        leaving = false;
        throw error;
    }
    source?.close?.();
    if (storage) postMessage({ type: "save-size", bytes: storage.saveBytes(titleId) });
    storage?.close?.();
    let token;
    try {
        token = await writeHandover(scope, title);
    } catch (error) {
        postMessage({ type: "notice", message: `Could not store the title switch. ${error.message}` });
    }
    postMessage({ type: "navigate", token, title });
}

// A posted task gives the worker a chance to receive host commands without the
// minimum delay browsers apply to nested timers.
const tickChannel = new MessageChannel();
let tickQueued = false;
tickChannel.port1.onmessage = () => {
    tickQueued = false;
    if (current) tick(current);
};

function schedule() {
    if (!tickQueued) {
        tickQueued = true;
        tickChannel.port2.postMessage(0);
    }
}

// Real Remotes by player slot (their device numbers and pointers), for the page's menus.
function publishRemotes(machine) {
    for (let slot = 0; slot < 4; slot++) {
        const base = REAL_REMOTES + slot * REAL_REMOTE_WORDS;
        const connected = machine.realRemote(slot, 0) > 0;
        const seen = connected && machine.realRemote(slot, 2) > 0;
        Atomics.store(control, base, Number(connected) | (Number(seen) << 1));
        Atomics.store(control, base + 1, connected ? machine.realRemote(slot, 1) : 0);
        Atomics.store(control, base + 2, seen ? Math.round(machine.realRemote(slot, 3) * 1e6) : 0);
        Atomics.store(control, base + 3, seen ? Math.round(machine.realRemote(slot, 4) * 1e6) : 0);
    }
}

function tick(run) {
    if (current !== run) return;
    try {
        const { machine } = run;
        const paused = Atomics.load(control, PAUSED) !== 0;
        if (paused) {
            if (!run.paused) {
                if (!run.together) machine.save();
                commitProgress(true);
                run.schedule.reset();
                run.pendingField = undefined;
                if (run.options.gpu) graphics.submit(PAUSE_DISPLAY, new Uint8Array());
            }
            run.paused = true;
            if (retrySaveAt) commitProgress();
            // The HOME screen reads real Remotes while the guest waits.
            machine.realPoll();
            publishRemotes(machine);
            // The others wait meanwhile, and hear that this side is still there.
            if (run.together) exchange(run, run.together.session);
            setTimeout(() => tick(run), 16);
            return;
        }
        if (run.paused) {
            run.anchor = performance.now() - 1000 * machine.metric(0) / run.coreHz;
            run.paused = false;
        }
        if (run.displayEdit) {
            const display = run.displayEdit;
            run.displayEdit = undefined;
            run.spin = display.pacing === "spin";
            Atomics.store(control, ADVANCE_US, run.align && display.frame_pacing === "default" ? 0 : -1);
            run.machine.displayAspect(false);
            if (run.options.gpu) graphics.submit(APPLY_DISPLAY, new Uint8Array());
            else run.pendingPolicy = display;
        }
        if (run.packs) exchangePacks(run);
        const slice = performance.now();
        let cycle, now;
        do {
            if (run.together) exchange(run, run.together.session);
            const token = Atomics.load(control, WAKE);
            const pace = machine.step();
            if (pace === 2) {
                // Somebody's input is late. The page wakes this when a packet comes.
                Atomics.wait(control, WAKE, token, 3);
                now = performance.now();
                run.anchor = now - 1000 * machine.metric(0) / run.coreHz;
                break;
            }
            if (pace === 3) {
                run.together.session.view();
                endSession(run, JSON.parse(run.together.told).ended ?? "");
                return;
            }
            if (!pace && run.together) {
                endSession(run, "The game ended.");
                return;
            }
            if (!pace) {
                run.warmer?.terminate();
                run.ended = true;
                current = undefined;
                machine.finish();
                storage?.commit();
                stats(run, performance.now());
                if (run.nextTitle && site) {
                    leave(run.nextTitle).catch(reportError);
                } else if (run.nextTitle) {
                    postMessage({ type: "notice", message: "Title switching requires a multi-title site." });
                    postMessage({ type: "finished" });
                } else {
                    postMessage({ type: "finished" });
                }
                return;
            }
            cycle = machine.metric(0);
            now = performance.now();
            if (run.together) {
                // This side is ahead of another: it goes a little slower, so that nobody has to wait.
                const held = machine.metric(7) / 1e6;
                run.anchor += held - run.together.held;
                run.together.held = held;
            }
            if (run.hurrying && (run.sound !== undefined || cycle - run.loadedCycles > HURRY_SECONDS * run.coreHz)) stopHurrying(run);
            if (!options.unpaced && !run.hurrying) {
                const target = run.anchor + 1000 * cycle / run.coreHz;
                if (target < now - 100) run.anchor = now - 1000 * cycle / run.coreHz - 100;
                // Only shorten an existing sleep. Guest time, catch-up and
                // audio watermarks continue to use the unadjusted target.
                const release = target - Math.max(0, Atomics.load(control, ADVANCE_US)) / 1000;
                if (release > now + 1) {
                    const token = Atomics.load(control, WAKE);
                    const fill = Atomics.load(control, AUDIO_FILL) / 1000;
                    if (!Atomics.load(control, AUDIO_ACTIVE) || fill >= 45 || target > now + 10) {
                        const until = now + Math.min(10, release - now);
                        // Performance pacing: the waits are 1-2 ms each, and a thread
                        // that sleeps that often runs its heavy fields on slow cores.
                        if (run.spin) while (performance.now() < until && Atomics.load(control, WAKE) === token);
                        else Atomics.wait(control, WAKE, token, until - now);
                        run.paceWaitMs += performance.now() - now;
                        break;
                    }
                }
            }
        } while (now - slice < 12 && Atomics.load(control, PAUSED) === 0);
        publishRemotes(machine);
        if (!run.together) commitProgress();
        if (now - run.previousStats > 500) stats(run, now);
        schedule();
    } catch (error) {
        run.warmer?.terminate();
        current = undefined;
        if (error instanceof GraphicsFailure && run.canRetry) {
            run.schedule.reset();
            retrySoftware(run).catch(runError);
            return;
        }
        try { run.machine.finish(); storage?.commit(); } catch { /* show the original error */ }
        // The ring only says that the graphics worker stopped. Its reason
        // follows through the page (graphics-failed), unless the worker hangs.
        if (error instanceof GraphicsFailure) graphicsStopped = setTimeout(runError, 1000, error);
        else runError(error);
    }
}

function stats(run, now) {
    const { machine } = run;
    const cycles = machine.metric(0);
    const fields = machine.metric(3);
    const translated = machine.metric(1);
    const fallback = machine.metric(2);
    const elapsed = (now - run.begin) / 1000;
    postMessage({
        type: "stats", cycles, fields, elapsed, translated, fallbackInstructions: fallback,
        speed: elapsed > 0 ? (cycles - run.loadedCycles) / run.coreHz / elapsed : 0,
        fieldMs: fields ? elapsed * 1000 / fields : 0,
        fallback: fallback / Math.max(translated + fallback, 1),
        audioMs: Atomics.load(control, AUDIO_FILL) / 1000,
        paceWaitMs: run.paceWaitMs,
        idleSkippedInstructions: machine.metric(6),
        startMemoryBytes: run.startMemoryBytes, memoryBytes: machine.memoryBytes(),
        ...source.stats?.(),
        ...(run.options.gpu ? graphics.stats() : {}),
    });
    run.previousStats = now;
}

async function handle(data) {
    if (leaving) return;
    switch (data.type) {
        case "setup": {
            control = new Int32Array(data.control);
            input = new Uint8Array(data.input);
            audio = new Int32Array(data.audio);
            hidIn = hidRing(data.hidIn);
            hidOut = hidRing(data.hidOut);
            packetsIn = data.packets && hidRing(data.packets);
            build = data.build;
            site = !!build.site;
            titleId = build.title;
            let storageScope = site && build.console === "Wii" ? undefined : build.scope;
            try {
                if (site) scope = await siteScope(new URL("../../", self.location.href));
                storageScope ??= scope;
                startStep("opens the saves");
                storage = await openStorage(storageScope, build.scope, build);
            } catch (error) {
                storage = temporaryStorage(storageScope, build.scope);
                const advice = storage.export ? " Export your saves before closing this page." : "";
                postMessage({ type: "notice", message: `Browser storage is unavailable. Saves last only in this tab.${advice} ${error.message}` });
            }
            settings = storedSettings();
            autoResume = !!data.autoResume;
            resumeWanted = !!data.resume;
            // Nothing stored changes until a game runs, so a failed start loses nothing.
            discardResume = autoResume && !resumeWanted;
            // Read before the resume state can become the newest place.
            const earlier = data.earlier
                ? await storage.readPlace().catch(error => console.warn("kept place", error)) : undefined;
            if (autoResume || resumeWanted) {
                try {
                    // The writer holds the resume files. Read them before opening it.
                    if (resumeWanted) pendingResume = await storage.readState("resume");
                    const attempted = pendingResume && await storage.resumeAttempted(pendingResume.id);
                    resumeWriter = await storage.stateWriter("resume");
                    if (attempted) {
                        // No newer state followed the last load, as after a crash.
                        const outcome = await setAside(pendingResume.bytes);
                        pendingResume = undefined;
                        resumeNotice = `The game started fresh.${setAsideStatus[outcome]}`;
                    }
                } catch (error) {
                    holdResume();
                    pendingResume = undefined;
                    postMessage({ type: "notice", message: `Automatic resume is unavailable. Your previous place was left alone. ${error.message}` });
                }
            }
            if (earlier) {
                // The newest kept place instead. It stays.
                pendingResume = { bytes: earlier, place: true, displaced: pendingResume?.bytes };
                resumeNotice = undefined;
            }
            startStep("saves and place read");
            reportStates();
            // Report a compile failure from the start attempt. A failed warmup can be retried.
            moduleFor(settings);
            reportSettings();
            break;
        }
        case "graphics-presented":
            // A presentation or a persistent guest write makes an automatic
            // restart unsafe. Leave recovery to the player after that point.
            if (current) stopRetrying(current);
            break;
        case "graphics-drawn":
            startStep("first picture");
            if (current?.hurrying) stopHurrying(current);
            break;
        case "graphics-failed":
            graphics = undefined;
            if (options) options.capability = undefined;
            if (current?.options.gpu || graphicsStopped !== undefined) {
                const run = current;
                current = undefined;
                clearTimeout(graphicsStopped);
                graphicsStopped = undefined;
                run?.warmer?.terminate();
                run?.schedule.reset();
                if (run?.canRetry) await retrySoftware(run).catch(runError);
                else runError(new Error(`WebGPU stopped. ${data.message} Press Start to retry with software rendering.`));
            }
            break;
        case "graphics":
            graphics = graphicsRing(data.buffer).producer(data.port, data.notifyByPort);
            break;
        case "home":
            await leave(homeTitle);
            break;
        case "state":
            await stateCommand(data);
            break;
        case "state-picture":
            await keepPicture(data);
            break;
        case "start":
            await start(data.files, data.options, data.disc).catch(error => {
                if (!(error instanceof SessionEnded)) runError(error);
                else if (error.message) postMessage({ type: "together-ended", reason: error.message });
            });
            break;
        case "reset":
            if (await canRestart()) await start().catch(runError);
            break;
        case "settings":
            if (!await canRestart(storedSettings(data.settings))) {
                reportSettings();
                break;
            }
            if (current) stop(current);
            storage?.setSettings(data.settings);
            storage?.commit();
            settings = storedSettings();
            reportSettings();
            // A failed start leaves the source available for an explicit retry.
            if (lastRun) await start().catch(runError);
            break;
        case "page-settings":
            // Page-only settings (extension, swing strength) are saved without a restart.
            storage?.saveSettings({ ...storage.settings, ...data.changes });
            settings = storedSettings();
            postMessage({ type: "display-settings", settings });
            break;
        case "display-edit": {
            try {
                const identity = data.allGames ? undefined : displayIdentity(build);
                if (current && data.restart) {
                    await start(undefined, undefined, undefined, data);
                } else {
                    const filterOnly = Object.keys(data.edits).every(key => ["display_fit", "display_filter", "sharpness", "display_crt", "crt_strength", "renderer"].includes(key));
                    if (current?.options.gpu && !filterOnly) prepareGraphics(PREPARE_DISPLAY, data.effective);
                    await saveDisplay(identity, data.edits);
                    if (current) {
                        if (!filterOnly) current.displayEdit = data.effective;
                        postMessage({ type: "picture-filter", display: data.effective });
                    }
                }
                postMessage({ type: "display-edit-result" });
            } catch (error) {
                postMessage({ type: "display-edit-result", error: error.message });
            }
            break;
        }
        case "calibrate":
            if (current) {
                try {
                    current.machine.calibrate(data.action, ...data.point);
                } catch (error) {
                    postMessage({ type: "calibration-error", message: error.message });
                }
            }
            break;
        case "pointer-frame":
            try {
                if (["probing", "marking"].includes(current?.calibration?.stage)) current.machine.observe(data.observation);
            } finally {
                postMessage({ type: "pointer-frame-consumed", token: data.token });
            }
            break;
        case "field-presented":
            outstandingField = false;
            if (lastRun) present(lastRun);
            break;
        case "report":
            lastRun?.machine.report();
            break;
        case "record":
            if (lastRun) {
                lastRun.recording = true;
                try {
                    lastRun.machine.record();
                } finally {
                    lastRun.recording = false;
                }
            }
            break;
        case "together-keep":
            keepSession(data.keep);
            break;
        case "export":
            current?.machine.save();
            commitProgress(true);
            if (storage?.export) {
                const archive = storage.export();
                postMessage({ type: "archive", data: archive }, [archive.buffer]);
            }
            break;
        case "import":
            if (!storage?.import) throw new Error("Storage import is unavailable.");
            if (!await canRestart()) break;
            if (current) stop(current);
            storage.import(data.data);
            storage.commit();
            settings = storedSettings();
            reportSettings();
            await start().catch(runError);
            break;
    }
}

let busy = false;
self.onmessage = async ({ data }) => {
    if (data.type === "together") {
        try { together(data); } catch (error) { reportError(error); }
        return;
    }
    if (data.type === "state" && data.op === "quit") {
        // The closing page waits for this, so it goes before what is queued. All that `leave` stores is stored before it waits.
        if (!leaving) saveResume(current);
        if (control) Atomics.add(control, LEFT, 1);
        // After the answer, since closing a file waits for the page in Safari.
        closeFiles();
        return;
    }
    // A start that is under way can wait for this.
    if (data.type === "page-worker") return PageWorker.hear(data);
    queued.push(data);
    if (busy) return;
    busy = true;
    while (queued.length) {
        try {
            await handle(queued.shift());
        } catch (error) {
            reportError(error);
        }
    }
    busy = false;
};
