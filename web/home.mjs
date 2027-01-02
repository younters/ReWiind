import { combineDisplayEdits, readGlobalDisplay, showDisplayForm, writeGlobalDisplay } from "./display-settings.mjs";
import { homeTitle, readHandover, siteScope } from "./handover.mjs";
import {
    isStandard, learnPrompt, learner, padSamples, remoteSample, reportButtons,
} from "./gamepads.mjs";
import { addGame, addedGames, removeGame } from "./library.mjs";
import { hasKeptPlace } from "./states.mjs";
import { collectSite, restoreSite } from "./storage-format.mjs";
import { mapRemote } from "./dsu-host.mjs";
import { phoneHost } from "./phone-host.mjs";
import { sessionCode } from "./together-link.mjs";
import { menuButtons, POINTER } from "./phone-link.mjs";
import { remoteCursor } from "./pointer.mjs";

const grid = document.getElementById("grid");
const sort = document.getElementById("sort");
const status = document.getElementById("status");
const details = document.getElementById("details");
const home = new URL("./index.html", import.meta.url);
const params = new URLSearchParams(location.search);
// What the player chose in Settings goes before the system's look.
const look = stored("rewiind-rune-appearance")?.toLowerCase();
if (look === "dark" || look === "light") document.documentElement.dataset.look = look;
const shellBase = new URL("./shell/", home);
// Its files take the longest, so they load while the rest gets ready.
const loadShell = async () => {
    const shell = await import(new URL("app.js", shellBase).href);
    await shell.default({ module_or_path: new URL("app_bg.wasm", shellBase) });
    return shell;
};
const isDemo = !!document.querySelector('meta[name="rewiind-demo"]');
const early = isDemo && navigator.gpu && params.get("shell") !== "0" ? loadShell() : undefined;
early?.catch(() => {});
const demo = isDemo ? await import("./demo.mjs") : undefined;
// A tile launch resumes where the game was left (`resume`), starts `fresh` or goes back to an
// `earlier` place; a title switch (`launched`) does none of them (spec 06e section 5). `together` has the code of a
// session, or `host` for a new one.
const entryUrl = (title, how, value = 1) => new URL(`./titles/${title.key}/index.html?play=1&${how}=${value}`, home);
function stored(key) {
    try { return localStorage.getItem(key); } catch { return null; }
}
function activity(title) {
    const value = Number(stored("rewiind-played:" + title.key));
    return Number.isFinite(value) ? value : 0;
}
function banner(title) {
    if (title.sample) return demo.sampleBanner(title.sample);
    try { return JSON.parse(stored("rewiind-banner:" + title.key)) ?? {}; } catch { return {}; }
}
function name(title) {
    return title.banner.name || stored("rewiind-disc-name:" + title.key) || title.code;
}

async function homeDisplayCapabilities(titles) {
    if (!navigator.gpu || !globalThis.OffscreenCanvas) return undefined;
    const builds = await Promise.all(titles.filter(title => !title.pending).map(async title => {
        const response = await fetch(new URL(`./titles/${title.key}/build.json`, home));
        return response.ok && (await response.json()).gpu;
    }));
    if (!demo && !builds.some(Boolean)) return undefined;
    const adapter = await navigator.gpu.requestAdapter();
    if (!adapter) return undefined;
    const device = await adapter.requestDevice();
    try {
        const context = new OffscreenCanvas(1, 1).getContext("webgpu");
        if (!context) return undefined;
        context.configure({ device, format: navigator.gpu.getPreferredCanvasFormat() });
        return { maxTextureSize: device.limits.maxTextureDimension2D, samples: [1, 4] };
    } finally {
        device.destroy();
    }
}

const overlayKey = "rewiind-overlay";
const soundKey = "rewiind-sound";
function json(key) {
    try {
        const value = JSON.parse(stored(key) ?? "null");
        return value && typeof value === "object" && !Array.isArray(value) ? value : undefined;
    } catch {
        return undefined;
    }
}
function keep(key, value) {
    try { localStorage.setItem(key, value); } catch { /* this visit only */ }
}

// Site-wide storage for Options → Data management: each title's latest saved data
// and the site's `rewiind-*` preferences in one file.
// Added discs stay out (they are large and kept apart), and so does their list.
const STORAGE_FORMAT = "rewiind-site-storage";
async function exportSite() {
    const scopes = await collectSite(await navigator.storage.getDirectory());
    const local = {};
    for (let i = 0; i < localStorage.length; i++) {
        const key = localStorage.key(i);
        if (key?.startsWith("rewiind-") && key !== "rewiind-added") local[key] = localStorage.getItem(key);
    }
    const url = URL.createObjectURL(new Blob([JSON.stringify({ format: STORAGE_FORMAT, version: 1, scopes, local })]));
    const link = document.createElement("a");
    link.href = url;
    link.download = "rewiind-site.rewiind-storage.json";
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 10_000);
    return Object.keys(scopes).length;
}
async function importSite(file) {
    const archive = JSON.parse(await file.text());
    if (archive?.format !== STORAGE_FORMAT || archive.version !== 1) {
        throw new Error("This isn't a ReWiind site storage file.");
    }
    const count = await restoreSite(await navigator.storage.getDirectory(), archive.scopes);
    for (const [key, value] of Object.entries(archive.local ?? {})) {
        if (key.startsWith("rewiind-") && key !== "rewiind-added" && typeof value === "string") keep(key, value);
    }
    return count;
}

/**
 * The Rune home (docs/rune-gui-rust.md, slice 6): the shell bundle draws the home menu full
 * window and calls `globalThis.rewiindShell` for everything it shows or changes. Returns false
 * when the site has no bundle or the browser no WebGPU; the page then shows its list.
 */
async function startRune(titles, pending) {
    if (params.get("shell") === "0" || !navigator.gpu) return false;
    if (!early) {
        const head = await fetch(new URL("app.js", shellBase), { method: "HEAD", cache: "no-store" }).catch(() => undefined);
        if (!head?.ok) return false;
    }
    const news = { changed: false, busy: null, messages: [] };
    const note = message => { news.messages.push(message); };
    const cache = {
        display: await readGlobalDisplay(),
        capability: undefined,
    };
    homeDisplayCapabilities(titles).then(found => { cache.capability = found; }, () => {});
    const onTouch = matchMedia("(pointer: coarse) and (hover: none)").matches;
    const picker = document.createElement("input");
    picker.type = "file";
    picker.multiple = true;
    picker.accept = ".iso,.gcm,.wad,.wbfs,.rvz,.ciso,.gcz";
    // iOS dims files whose endings it does not know.
    if (onTouch) picker.accept = "";
    picker.hidden = true;
    document.body.append(picker);
    // Keep a failed first download visible without opening the message board.
    let sampleError;
    const hint = () => {
        if (sampleError && performance.now() < sampleError.until) return sampleError.message;
        if (!demo || titles.some(title => !title.pending)) return null;
        if (titles.length) return onTouch ? "Try a sample or tap the disc to add a game." : "Try a sample or drop in your own game.";
        return onTouch ? "Tap the disc to add a GameCube or Wii game." : "Drop a GameCube or Wii game here, or click the disc. It never leaves this computer.";
    };
    const progress = name => ({ step, part }) => {
        news.busy = `${name}: ${step}${part === undefined ? "…" : ` ${Math.floor(part * 100)}%`}`;
    };
    const build = async files => {
        for (const file of files) {
            try {
                const title = await demo.add(file, progress(file.name));
                title.banner = banner(title);
                const at = titles.findIndex(own => own.key === title.key);
                titles.splice(at < 0 ? titles.length : at, at < 0 ? 0 : 1, title);
                builds.delete(title.key);
                findPlaces();
                note(`${name(title)} is ready to play.`);
            } catch (error) {
                note(`${file.name}: ${error.message}`);
            }
        }
    };
    const add = async files => {
        if (!files.length) return;
        if (demo) {
            if (news.busy) return note("Wait until the game before it is ready.");
            if (game) return;
            news.busy = "Reading the new game…";
            await build(files);
            news.busy = null;
            news.changed = true;
            return;
        }
        news.busy = "Reading the new game…";
        for (const file of files) {
            try {
                const entry = await addGame(file, titles, home);
                note(entry.key ? `Added ${entry.name}.` : `${entry.name} isn't built for this site.`);
            } catch (error) {
                note(`${file.name}: ${error.message}`);
            }
        }
        news.busy = null;
        news.changed = true;
    };
    picker.onchange = () => { add([...picker.files]); picker.value = ""; };
    document.addEventListener("dragover", event => event.preventDefault());
    document.addEventListener("drop", event => { event.preventDefault(); add([...event.dataTransfer.files]); });
    // The titles with an earlier place to go back to.
    const places = new Set();
    const findPlaces = () => Promise.all(titles.filter(title => !title.pending).map(async title => {
        const build = builds.get(title.key) ?? await fetch(new URL(`./titles/${title.key}/build.json`, home))
            .then(response => response.json());
        builds.set(title.key, build);
        const scope = build.console === "Wii" ? await siteScope(new URL("./", home)) : build.scope;
        const kept = await hasKeptPlace(scope, build);
        if (kept === places.has(title.key)) return;
        if (kept) places.add(title.key); else places.delete(title.key);
        news.changed = true;
    }).map(found => found.catch(error => console.warn("kept places", error))));
    const builds = new Map();
    findPlaces();
    const tiles = () => {
        const added = addedGames();
        const kept = new Set(added.map(entry => entry.key).filter(Boolean));
        const pad = onTouch || Array.from(navigator.getGamepads?.() ?? []).some(Boolean);
        const list = titles.map(title => {
            const banner = title.banner.rgba?.length === 96 * 32 * 4 ? title.banner.rgba : undefined;
            const played = activity(title);
            return {
                key: title.key, name: name(title), banner,
                sample: !!title.sample, pending: !!title.pending,
                detail: title.sample ? (pad ? title.sample.pad : title.sample.detail) :
                    [title.platform, title.code, kept.has(title.key) && !demo ? "disc kept in this browser" : ""].filter(Boolean).join(" · "),
                lastPlayed: played ? Math.floor(played / 1000) : undefined,
                playSeconds: Number(stored("rewiind-play-seconds:" + title.key)) || 0,
                keptPlace: places.has(title.key),
            };
        });
        for (const entry of added.filter(entry => !entry.key)) {
            list.push({
                key: "added:" + entry.id, name: entry.name, detail: [entry.code, entry.file].filter(Boolean).join(" · "),
                unavailable: "Not built for this site. Build it with rewiind build <disc> --target web --site <dir>.",
            });
        }
        return list.sort((a, b) => Number(!!a.pending) - Number(!!b.pending)
            || (b.lastPlayed ?? 0) - (a.lastPlayed ?? 0) || a.name.localeCompare(b.name));
    };
    // The seamless flow: a title plays in a full-window frame over the menu (its page with
    // `embed=1`), behind a fade to black, and leaves by the frame's removal, which ends its
    // workers. Full screen belongs to this page, so it lasts across titles.
    const veil = document.createElement("div");
    veil.id = "veil";
    veil.style.cssText = "position:fixed;inset:0;z-index:3;background:#000;opacity:0;pointer-events:none;transition:opacity .35s ease";
    document.body.append(veil);
    // What the veil says while a game starts: its name, the step, and after a while why it takes long.
    const showStart = title => {
        const part = (tag, className, text = "") => Object.assign(document.createElement(tag), { className, textContent: text });
        const step = part("p", "step", "Opening the game…"), patience = part("p", "patience");
        step.setAttribute("role", "status");
        const box = part("div", "start");
        box.append(document.querySelector("#splash svg").cloneNode(true), part("h2", "", name(title)), step, part("div", "bar"), patience);
        veil.replaceChildren(box);
        const since = performance.now();
        const clock = setInterval(() => {
            const seconds = Math.floor((performance.now() - since) / 1000);
            if (seconds >= 5) patience.textContent = `Everything runs on this device, so a big game can take a minute to start. ${seconds} s so far.`;
        }, 1000);
        return { say(text) { step.textContent = text; }, end() { clearInterval(clock); } };
    };
    const fade = to => new Promise(resolve => {
        veil.style.pointerEvents = to ? "auto" : "none";
        if (Number(veil.style.opacity) === to) return resolve();
        veil.style.opacity = String(to);
        setTimeout(resolve, 380);
    });
    let game, lost = false;
    const showList = () => location.replace(new URL("?shell=0", home));
    // Real Wii Remotes on the menu: the WebHID devices this site was already allowed (on a
    // title page), released while a title plays so its page can open them.
    const remotes = new Map();
    const wiiRemotes = [{ vendorId: 0x057e, productId: 0x0306 }, { vendorId: 0x057e, productId: 0x0330 }];
    const openRemotes = async () => {
        if (!navigator.hid || game) return;
        const known = await navigator.hid.getDevices().catch(() => []);
        for (const device of known) {
            if (remotes.has(device) || !wiiRemotes.some(f => f.vendorId === device.vendorId && f.productId === device.productId)) continue;
            try {
                if (!device.opened) await device.open();
            } catch {
                continue;
            }
            if (game) break;
            remotes.set(device, 0);
            device.oninputreport = event => {
                const data = new Uint8Array(event.data.buffer, event.data.byteOffset, event.data.byteLength);
                const buttons = reportButtons(event.reportId, data);
                if (buttons !== undefined && remotes.has(device)) remotes.set(device, buttons);
            };
        }
    };
    const closeRemotes = async () => {
        const open = [...remotes.keys()];
        remotes.clear();
        for (const device of open) {
            device.oninputreport = null;
            await device.close().catch(() => {});
        }
    };
    // Phones and DSU Remotes on the menu: this page holds the phone room (the same one, kept in
    // session storage) and the DSU relay until a title opens, whose page then takes them.
    let phones;
    const openPhones = () => {
        if (phones || game) return;
        phones = phoneHost();
        phones.panelShown(false);
        phones.dsu.setSession(true, true);
        phones.start();
    };
    const closePhones = () => {
        phones?.close();
        phones = undefined;
    };
    // Every Remote by player slot (real ones by connection order: the page sees no slot LEDs).
    const menuRemotes = () => {
        if (game) return [];
        const list = [...remotes.values()].map((buttons, slot) => ({ slot, source: "hid", buttons, pointer: null }));
        phones?.slots().forEach((phone, slot) => {
            if (phone && !phone.unknown) {
                list.push({ slot, source: "phone", buttons: menuButtons(phone), pointer: phone.flags & POINTER ? phone.pointer : null });
            }
        });
        phones?.dsu.targets(performance.now()).remote.forEach((target, slot) => {
            if (target) list.push({ slot, source: "dsu", buttons: mapRemote(target.report, undefined, target.config).buttons, pointer: target.point ?? null });
        });
        return list.sort((a, b) => a.slot - b.slot);
    };
    // The Remote pointer moves Rune's hand cursor; A on the pointing Remote clicks.
    const cursor = remoteCursor();
    let pointed = [];
    const menuCanvas = () => [...document.querySelectorAll("canvas")]
        .reduce((best, canvas) => !best || canvas.clientWidth * canvas.clientHeight > best.clientWidth * best.clientHeight ? canvas : best, undefined);
    const point = () => {
        pointed = game || document.visibilityState === "hidden" ? (cursor.hide(), []) : cursor.update(menuCanvas(), menuRemotes());
        requestAnimationFrame(point);
    };
    navigator.hid?.addEventListener("connect", () => openRemotes());
    navigator.hid?.addEventListener("disconnect", ({ device }) => remotes.delete(device));
    const toggleFullscreen = () => {
        if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
        else document.documentElement.requestFullscreen().catch(error => note(`Full screen: ${error.message}`));
    };
    document.addEventListener("keydown", event => {
        if (event.code === "KeyO" && !event.repeat && !game) toggleFullscreen();
    });
    // A phone or tablet without other controls plays on its own screen: held upright, the controller is under the game.
    const touchOnly = matchMedia("(pointer: coarse) and (hover: none)"), upright = matchMedia("(orientation: portrait)");
    const arrange = () => {
        if (!game?.pad) return;
        const { frame, pad } = game;
        pad.style.display = upright.matches ? "block" : "none";
        frame.style.height = upright.matches ? "min(75vw, 45%)" : "100%";
        pad.style.top = "min(75vw, 45%)";
        pad.style.height = "calc(100% - min(75vw, 45%))";
    };
    const addPad = () => {
        const pad = document.createElement("iframe");
        pad.src = new URL("./remote?here=1", home).href;
        pad.title = "Controller";
        pad.allow = "accelerometer; gyroscope; magnetometer; screen-wake-lock";
        pad.style.cssText = "position:fixed;left:0;width:100%;border:0;z-index:2";
        game.pad = pad;
        document.body.append(pad);
        arrange();
    };
    upright.addEventListener("change", arrange);
    window.addEventListener("message", ({ origin, source, data }) => {
        if (origin !== location.origin || !data?.rewiind || !game?.pad) return;
        if (data.type === "pad" && source === game.pad.contentWindow) game.frame.contentWindow?.postMessage(data, location.origin);
        if (data.type === "to-pad" && source === game.frame.contentWindow) game.pad.contentWindow?.postMessage(data, location.origin);
    });
    const launch = async (title, how, value) => {
        if (game) return;
        if (demo) {
            if (news.busy) return note("Wait until the new game is ready.");
            sampleError = undefined;
            news.busy = "Preparing the game…";
            try {
                const added = await demo.prepare(title, progress(name(title)));
                if (added) {
                    Object.assign(title, added);
                    news.changed = true;
                }
            } catch (error) {
                if (title.sample) sampleError = {
                    message: error.message.length < 80 ? error.message : "The sample couldn’t start. See the message board for details.",
                    until: performance.now() + 9000,
                };
                return note(`${name(title)}: ${error.message}`);
            } finally {
                news.busy = null;
            }
            if (game) return;
        }
        game = { title, start: showStart(title) };
        closePhones();
        await Promise.all([fade(1), closeRemotes()]);
        const frame = document.createElement("iframe");
        const url = entryUrl(title, how, value);
        url.searchParams.set("embed", "1");
        frame.src = url.href;
        frame.id = "game";
        frame.title = name(title);
        frame.allow = "fullscreen; gamepad; hid; autoplay; screen-wake-lock";
        frame.style.cssText = "position:fixed;inset:0;width:100%;height:100%;border:0;z-index:2;background:#000";
        frame.addEventListener("load", () => frame.contentWindow?.focus());
        game.frame = frame;
        if (demo && touchOnly.matches) addPad();
        // Shown when the first picture arrives, or after a while in any case.
        game.timer = setTimeout(() => fade(0), 180_000);
        document.body.append(frame);
    };
    const close = async message => {
        if (!game) return;
        const { frame, pad, timer, start } = game;
        clearTimeout(timer);
        start.end();
        veil.replaceChildren();
        await fade(1);
        frame?.remove();
        pad?.remove();
        game = undefined;
        if (lost) return showList();
        news.changed = true;
        findPlaces();
        if (message) note(message);
        openRemotes();
        openPhones();
        await fade(0);
        document.querySelector("canvas")?.focus({ preventScroll: true });
    };
    window.addEventListener("message", async event => {
        const data = event.data;
        if (event.origin !== location.origin || !data?.rewiind || !game || event.source !== game.frame?.contentWindow) return;
        if (data.type === "failed" || data.type === "needs-disc") console.warn(`Title page: ${data.type} ${data.message ?? ""}`);
        switch (data.type) {
            case "playing":
                clearTimeout(game.timer);
                game.start.end();
                fade(0);
                break;
            case "lobby":
                // The page shows something itself before its game does.
                clearTimeout(game.timer);
                fade(0);
                break;
            case "status":
                game.start.say(String(data.message ?? ""));
                break;
            case "fullscreen":
                toggleFullscreen();
                break;
            case "needs-disc":
                close(`${name(game.title)}: its disc isn't on this server or kept in this browser. Add it with the add-game tile.`);
                break;
            case "failed":
                close(`${name(game.title)}: ${data.message}`);
                break;
            case "navigate": {
                // HOME's Wii Menu, or the guest starting another title (its handover).
                let next = data.title;
                if (data.token) {
                    try {
                        next = await readHandover(await siteScope(new URL("./", home)), data.token);
                    } catch (error) {
                        note(error.message);
                    }
                }
                const match = next && next !== homeTitle && titles.find(title => title.title === next);
                await close();
                if (match) launch(match, "launched");
                break;
            }
        }
    });
    let learned = {};
    try { learned = JSON.parse(stored("rewiind-pad-mappings") ?? "{}") ?? {}; } catch { /* standard pads only */ }
    // Gamepad mapping learning (Options → Controls), as on a title page; the menu ignores the
    // pads meanwhile.
    let learning, learnMessage = "";
    const connectedPads = () => [...(navigator.getGamepads?.() ?? [])].filter(Boolean);
    const learnStep = () => {
        if (!learning) return;
        const pad = navigator.getGamepads?.()[learning.index];
        if (!pad || pad.id !== learning.id) {
            learnMessage = "The controller disconnected.";
            learning = undefined;
            return;
        }
        learning.learner.sample(pad);
        if (learning.learner.done) {
            learned[learning.id] = learning.learner.map;
            keep("rewiind-pad-mappings", JSON.stringify(learned));
            learnMessage = `Learned ${Object.keys(learning.learner.map).length} inputs for ${learning.id}.`;
            learning = undefined;
            return;
        }
        learnMessage = learnPrompt(learning.learner.source);
        requestAnimationFrame(learnStep);
    };
    // Storage import goes through its own picker.
    const storagePicker = document.createElement("input");
    storagePicker.type = "file";
    storagePicker.accept = ".json,application/json";
    storagePicker.hidden = true;
    document.body.append(storagePicker);
    storagePicker.onchange = () => {
        const file = storagePicker.files[0];
        storagePicker.value = "";
        if (!file) return;
        importSite(file).then(count => {
            note(`Imported storage for ${count} title${count === 1 ? "" : "s"}.`);
            news.changed = true;
        }, error => note(`Import: ${error.message}`));
    };
    let persisted = false;
    navigator.storage?.persisted?.().then(value => { persisted = value; }).catch(() => {});
    globalThis.rewiindShell = {
        tiles,
        cover: key => titles.find(title => title.key === key)?.banner.cover,
        // The menu's controllers, mapped by the shell as on the desktop; none while a title
        // plays (it has them).
        pads: () => {
            if (game || (!navigator.getGamepads && !navigator.hid)) return null;
            if (learning) return [];
            return [...padSamples(navigator.getGamepads?.() ?? [], learned), ...pointed.map(remote => remoteSample(remote.buttons))];
        },
        // Live input for the shell's pages, as on a title page (`inputs`).
        inputs: () => ({
            pads: padSamples(navigator.getGamepads?.() ?? [], learned),
            remotes: menuRemotes(),
        }),
        // Phones pair here until a title opens (its page then holds the room); storage here is
        // the whole site's.
        state: () => ({
            phone: phones?.info() ?? { available: false, url: null, qr: null, peers: [] },
            storage: { persistent: persisted, enabled: !!navigator.storage?.getDirectory && !game },
            pads: connectedPads().map((pad, slot) => ({ slot, id: pad.id, standard: isStandard(pad), learned: !!learned[pad.id] })),
            learning: learning ? { id: learning.id, source: learning.learner.source ?? null, prompt: learnMessage, done: false }
                : learnMessage ? { id: null, source: null, prompt: learnMessage, done: true } : null,
        }),
        learn({ action, slot }) {
            const pad = connectedPads()[slot];
            if (action === "start") {
                if (!pad) throw new Error("No controller in that slot.");
                learning = { index: pad.index, id: pad.id, learner: learner(pad) };
                learnStep();
            } else if (action === "skip") {
                learning?.learner.skip();
                learnStep();
            } else if (action === "cancel") {
                learning = undefined;
                learnMessage = "";
            } else if (action === "forget") {
                if (!pad) throw new Error("No controller in that slot.");
                delete learned[pad.id];
                keep("rewiind-pad-mappings", JSON.stringify(learned));
            } else {
                throw new Error("Unknown learning action.");
            }
        },
        exportStorage() {
            if (game) throw new Error("Close the game first.");
            exportSite().then(count => note(`Exported storage for ${count} title${count === 1 ? "" : "s"}.`),
                error => note(`Export: ${error.message}`));
        },
        importStorage() {
            if (game) throw new Error("Close the game first.");
            storagePicker.click();
        },
        poll() {
            const out = { changed: news.changed, busy: news.busy ?? hint(), messages: news.messages, playing: Boolean(game), phones: !!phones?.info().available };
            news.changed = false;
            news.messages = [];
            return out;
        },
        play(key) {
            const how = ["fresh", "earlier", "together"].find(how => key.startsWith(how + ":")) ?? "resume";
            if (how !== "resume") key = key.slice(how.length + 1);
            const title = titles.find(title => title.key === key);
            if (!title) throw new Error("This game isn't on the site.");
            launch(title, how, how === "together" ? "host" : undefined);
        },
        freshStarts: () => true,
        credits(key) {
            const sample = titles.find(title => title.key === key)?.sample;
            if (sample && !news.busy && !game) location.assign(new URL("./samples/#" + sample.slug, home));
        },
        pick() { picker.click(); },
        remove(key) {
            if (key.startsWith("added:")) {
                removeGame(key.slice(6)).finally(() => { news.changed = true; });
                return;
            }
            if (demo) {
                if (game || news.busy) return note("Wait until the game is ready.");
                news.busy = "Removing the game…";
                demo.remove(key).then(() => {
                    const at = titles.findIndex(title => title.key === key);
                    if (at < 0) return;
                    builds.delete(key);
                    places.delete(key);
                    if (titles[at].sample) titles[at].pending = true;
                    else titles.splice(at, 1);
                    note("Removed the download. Your saves are kept.");
                }, error => note(error.message)).finally(() => { news.busy = null; news.changed = true; });
                return;
            }
            const entry = addedGames().find(entry => entry.key === key);
            if (!entry) throw new Error("This game is part of the site. Rebuild the site without it to remove it.");
            removeGame(entry.id).then(() => note("Removed the disc kept in this browser.")).finally(() => { news.changed = true; });
        },
        settings() {
            const capability = cache.capability;
            return {
                display: cache.display,
                capabilities: capability ? { maxTextureSize: capability.maxTextureSize, samples: capability.samples } : null,
                sound: json(soundKey) ?? { volume: 1, mute: false },
                overlay: json(overlayKey) ?? {},
                dsu: json("rewiind-dsu") ?? {},
            };
        },
        // Controls (the configuration file's controller keys), read by every title page.
        controls: () => json("rewiind-controls") ?? {},
        saveControls(config) { keep("rewiind-controls", JSON.stringify(config)); },
        // What the Controllers screen can pick for each port (spec 06d): gamepads by index,
        // the keyboard, phone remotes and WebHID Remotes; the browser serves no DSU itself.
        sources: () => ({
            gamepads: [...(navigator.getGamepads?.() ?? [])].map(pad => pad ? { name: pad.id } : null),
            keyboard: true,
            phones: true,
            hid: !!navigator.hid,
        }),
        // The DSU relay's server (dsu-host.mjs's preferences); the next title connects to it.
        saveDsu(server) {
            if (!server) {
                localStorage.removeItem("rewiind-dsu");
                return;
            }
            keep("rewiind-dsu", JSON.stringify(server));
        },
        saveDisplay(edits) {
            const changes = Object.fromEntries(Object.entries(edits).map(([key, value]) => [key, value ?? undefined]));
            cache.display = combineDisplayEdits(cache.display, undefined, changes);
            writeGlobalDisplay(changes).catch(error => note(`Display settings: ${error.message}`));
        },
        saveSound(sound) { keep(soundKey, JSON.stringify(sound)); },
        overlay: () => json(overlayKey) ?? {},
        saveOverlay(value) { keep(overlayKey, JSON.stringify(value)); },
        // The shell has no graphics device any more: the page's list, once no game plays.
        lost() {
            lost = true;
            if (!game) showList();
        },
    };
    const shell = await (early ?? loadShell());
    document.body.dataset.shell = "rune";
    shell.start_home();
    openRemotes();
    openPhones();
    point();
    if (pending) launch(pending, "launched");
    // A link to a session has its code after the `#`, so no request has it.
    const join = () => {
        if (!location.hash.startsWith("#together=")) return;
        const code = sessionCode(location.hash);
        history.replaceState(null, "", home);
        if (game) return note("Close the game first, then open the link again.");
        if (!code) return note("This link is incomplete. Ask for it again.");
        const title = titles.find(title => title.code === code.game);
        if (!title) return note("You need your own copy of this game to join. Add it, then open the link again.");
        launch(title, "together", `${code.room}.${code.join}`);
    };
    window.addEventListener("hashchange", join);
    join();
    return true;
}

async function main() {
    let list;
    if (demo) {
        await demo.start();
        list = demo.titles();
    } else {
        const response = await fetch("./site.json");
        if (!response.ok) throw new Error("Site catalog unavailable.");
        list = await response.json();
    }
    const titles = list.filter(title => /^[a-f0-9]{64}$/.test(title.key));
    const settings = document.getElementById("settings");
    const dialog = document.getElementById("display-settings");
    settings.onclick = async () => {
        settings.disabled = true;
        try {
            const global = await readGlobalDisplay();
            const capability = await homeDisplayCapabilities(titles).catch(() => undefined);
            showDisplayForm(dialog, { global, capability }, ({ edits }) => writeGlobalDisplay(edits));
        } catch (error) {
            status.textContent = error.message;
        } finally {
            settings.disabled = false;
        }
    };
    for (const title of titles) title.banner = banner(title);
    let next = params.get("next");
    if (params.has("handover")) {
        try {
            next = await readHandover(await siteScope(new URL("./", home)), params.get("handover"));
        } catch (error) {
            status.textContent = error.message;
        }
    }
    if (params.has("handover") || params.has("next")) history.replaceState(null, "", home);
    let pending;
    if (next && next !== homeTitle && /^[a-f0-9]{16}$/.test(next)) {
        pending = titles.find(title => title.title === next);
        if (!pending) status.textContent = `Title ${next.slice(0, 8)}-${next.slice(8)} is unavailable.`;
    }
    try {
        if (await startRune(titles, pending)) return;
    } catch (error) {
        delete document.body.dataset.shell;
        console.warn("Rune home unavailable", error);
    }
    document.body.dataset.shell = "list";
    if (demo && !titles.length) throw new Error("ReWiind's screens could not start. Reload the page, or check that this browser has WebGPU.");
    if (pending) {
        location.replace(entryUrl(pending, "launched"));
        return;
    }
    const activate = tile => {
        for (const item of grid.children) {
            item.classList.toggle("active", item === tile);
            item.tabIndex = item === tile ? 0 : -1;
        }
        const title = titles.find(title => title.key === tile?.dataset.key);
        const played = title && activity(title);
        const saves = title && stored("rewiind-save-size:" + title.key);
        details.textContent = title ? [
            title.banner.full_name, title.banner.maker, title.banner.description,
            title.sample ? undefined : title.code, title.platform, played ? "Last played " + new Date(played).toLocaleString() : "Never played",
            saves !== null ? Number(saves).toLocaleString() + " save bytes" : undefined,
        ].filter(Boolean).join(" · ") : "";
        if (title?.sample) {
            const link = document.createElement("a");
            link.href = "./samples/#" + title.sample.slug;
            link.textContent = "Controls and credits";
            details.append(" · ", link);
        }
    };
    let preparing = false;
    const render = () => {
        titles.sort((a, b) => Number(!!a.pending) - Number(!!b.pending)
            || (sort.value === "played" ? activity(b) - activity(a) : 0)
            || name(a).localeCompare(name(b)));
        grid.replaceChildren();
        for (const title of titles) {
            const tile = document.createElement("a");
            tile.href = title.pending ? "./samples/#" + title.sample.slug : entryUrl(title, "resume");
            if (demo) tile.addEventListener("click", async event => {
                event.preventDefault();
                if (preparing) return;
                preparing = true;
                try {
                    await demo.prepare(title, ({ step }) => { status.textContent = step + "…"; });
                    location.assign(entryUrl(title, "resume"));
                } catch (error) {
                    status.textContent = error.message;
                    preparing = false;
                }
            });
            tile.dataset.key = title.key;
            const art = document.createElement("span");
            art.className = "art";
            art.dataset.platform = title.platform;
            const cover = title.sample && title.banner.cover;
            if (cover || title.banner.rgba?.length === 96 * 32 * 4) {
                const canvas = document.createElement("canvas");
                canvas.width = cover ? 504 : 96;
                canvas.height = cover ? 378 : 32;
                const pixels = new Uint8ClampedArray(cover || title.banner.rgba);
                canvas.getContext("2d").putImageData(new ImageData(pixels, canvas.width, canvas.height), 0, 0);
                art.append(canvas);
            } else {
                art.textContent = title.code;
            }
            const label = document.createElement("span");
            label.className = "label";
            label.textContent = name(title);
            const platform = document.createElement("small");
            platform.className = "platform";
            platform.textContent = title.pending ? "Play sample" : title.platform;
            tile.append(art, label, platform);
            tile.addEventListener("pointerenter", () => activate(tile));
            tile.addEventListener("focus", () => activate(tile));
            grid.append(tile);
        }
        activate(grid.firstElementChild);
    };
    const move = action => {
        const tiles = [...grid.children];
        const active = grid.querySelector(".active");
        if (!active) return;
        if (action === "play") { active.click(); return; }
        const columns = getComputedStyle(grid).gridTemplateColumns.split(" ").length;
        const offsets = { left: -1, right: 1, up: -columns, down: columns };
        tiles[Math.max(0, Math.min(tiles.length - 1, tiles.indexOf(active) + offsets[action]))].focus();
    };
    const keys = { ArrowLeft: "left", ArrowRight: "right", ArrowUp: "up", ArrowDown: "down", Enter: "play", z: "play" };
    document.addEventListener("keydown", event => {
        if (dialog.open || event.target === settings || event.target === sort || details.contains(event.target) || !Object.hasOwn(keys, event.key)) return;
        event.preventDefault();
        move(keys[event.key]);
    });
    let previous;
    function poll() {
        const pad = [...(navigator.getGamepads?.() ?? [])].find(pad => pad?.mapping === "standard");
        const action = pad && [
            [pad.buttons[0]?.pressed, "play"],
            [pad.buttons[14]?.pressed || pad.axes[0] < -0.55, "left"],
            [pad.buttons[15]?.pressed || pad.axes[0] > 0.55, "right"],
            [pad.buttons[12]?.pressed || pad.axes[1] < -0.55, "up"],
            [pad.buttons[13]?.pressed || pad.axes[1] > 0.55, "down"],
        ].find(([pressed]) => pressed)?.[1];
        if (!dialog.open && action && action !== previous && document.hasFocus()) move(action);
        previous = action;
        requestAnimationFrame(poll);
    }
    sort.onchange = render;
    render();
    poll();
}

main().catch(error => {
    document.body.dataset.shell = "list";
    status.textContent = error.message;
});
