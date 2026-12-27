// The Rune shell's seamless flow in Chrome, end to end on a built site with two titles, driven
// by a Wii Remote: the home menu loads, the Remote starts the first game in place (a frame over
// the menu, no page load), its HOME opens HOME over the dimmed, paused game and B closes it,
// the Remote takes HOME to the Wii Menu, and a second game starts. Input goes through DevTools
// only (Input.dispatch* and a scripted WebHID Remote, whose reports the pages read as a real
// one's, and a scripted phone Remote whose pointer clicks the menu), never the OS.
//
//   node crates/cli/tests/web/rune-shell-check.mjs <alchemii> <site> <disc image>[|<disc image>] [screenshot dir]
//
// With ALCHEMII_SHELL_ADD=1 the server serves no disc: the disc goes in through the home's Add
// a game tile (the page's file picker), is kept in OPFS, and the title starts from there.
//
// Run with Node 22+ and a local Chrome. The site must hold the disc's title and the shell
// bundle (`alchemii build <disc> --target web --play --site <site>`).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { startChrome } from "../../../../scripts/chrome-session.mjs";
import { POINTER, encodeState, neutralState, toBase64 } from "../../web/phone-link.mjs";

// The scripted phone talks to the phone listener's self-signed HTTPS.
process.env.NODE_TLS_REJECT_UNAUTHORIZED = "0";

const [cli, site, disc, shots] = process.argv.slice(2);
if (!cli || !site || !disc) throw new Error("usage: rune-shell-check.mjs <alchemii> <site> <disc> [screenshot dir]");
if (shots) mkdirSync(shots, { recursive: true });
const chromium = process.env.ALCHEMII_CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const width = 1280, height = 800;
const adding = process.env.ALCHEMII_SHELL_ADD === "1";

const port = await new Promise(resolve => {
    const probe = createServer().listen(0, "127.0.0.1", () => {
        const { port } = probe.address();
        probe.close(() => resolve(port));
    });
});
const discs = disc.split("|");
const server = spawn(cli, ["serve", site, "--port", String(port), "--phone", "--phone-port", String(port + 1), ...(adding ? [] : discs.flatMap(disc => ["--disc", disc]))],
    { stdio: ["ignore", "ignore", "inherit"] });
const { profile, close } = startChrome(chromium, [
    ...(process.env.ALCHEMII_CHROME_HEADED === "1" ? [] : ["--headless=new"]),
    "--enable-unsafe-webgpu", "--remote-debugging-port=0", `--window-size=${width},${height}`,
    "--no-first-run", "--disable-background-networking", "--no-proxy-server",
    "--autoplay-policy=no-user-gesture-required",
]);

setTimeout(() => { server.kill(); console.error("rune-shell-check: not finished after 15 min, stopped"); process.exit(1); }, 15 * 60_000).unref();
let ws, next = 0;
const pending = new Map();
const logs = [];
function send(method, params = {}) {
    const id = ++next;
    return new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject });
        ws.send(JSON.stringify({ id, method, params }));
    });
}
async function evaluate(expression) {
    const result = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text);
    return result.result.value;
}
async function until(test, description, timeout = 60_000) {
    const deadline = Date.now() + timeout;
    for (;;) {
        try {
            const value = await test();
            if (value) return value;
        } catch (error) {
            if (!/context|navigat|not defined|null/i.test(error.message)) throw error;
        }
        if (Date.now() > deadline) throw new Error(`Timed out waiting for ${description}\n${logs.slice(-15).join("\n")}\n${await evaluate("document.title + \" \" + JSON.stringify(document.body?.dataset) + \" \" + document.getElementById(\"status\")?.textContent + \" | game: \" + document.getElementById(\"game\")?.contentDocument?.querySelector(\"#status\")?.textContent + \" | \" + document.getElementById(\"game\")?.contentDocument?.querySelector(\"#notice\")?.textContent + \" | veil: \" + document.getElementById(\"veil\")?.textContent + \" | frame: \" + document.getElementById(\"game\")?.src + \" doc: \" + document.getElementById(\"game\")?.contentDocument?.URL + \" \" + document.getElementById(\"game\")?.contentDocument?.body?.innerText?.slice(0, 200)").catch(e => e.message)}`);
        await delay(100);
    }
}
async function shot(name) {
    if (!shots) return;
    const { data } = await send("Page.captureScreenshot", { format: "png" });
    writeFileSync(join(shots, `${name}.png`), Buffer.from(data, "base64"));
}
async function click(x, y) {
    for (const type of ["mouseMoved", "mousePressed", "mouseReleased"]) {
        await send("Input.dispatchMouseEvent", { type, x, y, button: "left", buttons: type === "mousePressed" ? 1 : 0, clickCount: 1 });
        await delay(30);
    }
}
async function key(code, keyName = code) {
    const windowsVirtualKeyCode = { Escape: 27, ArrowRight: 39, Enter: 13 }[code] ?? 0;
    for (const type of ["rawKeyDown", "keyUp"]) {
        await send("Input.dispatchKeyEvent", { type, code, key: keyName, windowsVirtualKeyCode });
    }
}
// The playing title's page, inside the home page's frame.
const G = `document.getElementById("game")?.contentDocument`;
const fields = () => evaluate(`Number(${G}?.querySelector("#stats")?.dataset.fields ?? 0)`);
const status = () => evaluate(`${G}?.querySelector("#status")?.textContent`);
// One press of the scripted Remote's button (its core-button bit), as a 0x30 report to
// whichever page holds the device.
const RIGHT = 0x200, LEFT = 0x100, A = 0x8, B = 0x4, HOME = 0x80;
async function remote(bit) {
    const report = word => `__remote.oninputreport?.({ reportId: 0x30, data: new DataView(new Uint8Array([${word >> 8}, ${word & 255}]).buffer) })`;
    await evaluate(report(bit));
    await delay(150);
    await evaluate(report(0));
    await delay(150);
}

// A phone Remote joined through the room's link, sending its state over the relay (it never
// answers the page's WebRTC offer): `point` aims it at the window, `press` holds a button.
async function scriptedPhone(link) {
    const url = new URL(link);
    const [room, secret] = url.hash.slice(1).split(".");
    const joined = await fetch(`${url.origin}/__phone/join`, {
        method: "POST", headers: { "Alchemii-Phone": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ room, join: secret, name: "Scripted phone" }),
    });
    assert.ok(joined.ok, `the phone joins (${joined.status})`);
    const { peer, token } = await joined.json();
    const headers = { "Alchemii-Phone": "1", "Content-Type": "application/json", "Alchemii-Room": room, "Alchemii-Peer": peer, "Alchemii-Token": token };
    const state = { ...neutralState(), flags: POINTER };
    let seq = 0;
    const sendState = () => fetch(`${url.origin}/__phone/send`, {
        method: "POST", headers, body: JSON.stringify({ t: "s", b: toBase64(encodeState(state, ++seq)) }),
    }).catch(() => {});
    const timer = setInterval(sendState, 40);
    return {
        point(x, y) { state.pointer = [x / width, y / height]; },
        async press(bit) {
            state.remote = bit;
            await delay(250);
            state.remote = 0;
            await delay(250);
        },
        stop() { clearInterval(timer); },
    };
}

try {
    // The page target.
    const devtools = join(profile, "DevToolsActivePort");
    await until(() => existsSync(devtools), "Chrome startup");
    const [devtoolsPort] = readFileSync(devtools, "utf8").split("\n");
    const targets = await (await fetch(`http://127.0.0.1:${devtoolsPort}/json/list`)).json();
    const page = targets.find(target => target.type === "page");
    ws = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = reject; });
    ws.onmessage = ({ data }) => {
        const message = JSON.parse(data);
        if (message.method === "Runtime.consoleAPICalled") logs.push(message.params.args.map(arg => arg.value ?? arg.description).join(" "));
        if (message.method === "Runtime.exceptionThrown") logs.push(message.params.exceptionDetails.exception?.description ?? "exception");
        if (message.method === "Page.fileChooserOpened") {
            send("DOM.setFileInputFiles", { files: [discs[0]], backendNodeId: message.params.backendNodeId });
        }
        const waiter = pending.get(message.id);
        if (!waiter) return;
        pending.delete(message.id);
        if (message.error) waiter.reject(new Error(message.error.message));
        else waiter.resolve(message.result);
    };
    await send("Runtime.enable");
    await send("Page.enable");
    await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
    // Every frame: Rune's presents counted (the game's canvas belongs to its graphics worker,
    // so main-thread presents are Rune's), and one scripted standard gamepad on the top page.
    await send("Page.addScriptToEvaluateOnNewDocument", { source: `
        globalThis.runePresents = 0;
        if (globalThis.GPUCanvasContext) {
            const original = GPUCanvasContext.prototype.getCurrentTexture;
            GPUCanvasContext.prototype.getCurrentTexture = function () { runePresents++; return original.call(this); };
        }
        if (window === window.top) {
            window.__remote = { vendorId: 0x057e, productId: 0x0306, productName: "Nintendo RVL-CNT-01", opened: false,
                oninputreport: null, async open() { this.opened = true; }, async close() { this.opened = false; },
                async sendReport() {} };
        }
        Object.defineProperty(navigator, "hid", { value: {
            getDevices: async () => [window.top.__remote], requestDevice: async () => [window.top.__remote],
            addEventListener() {},
        } });` });
    if (adding) {
        await send("DOM.enable");
        await send("Page.setInterceptFileChooserDialog", { enabled: true });
    }

    // 1. The home menu: Rune draws it full window, with the site's titles as tiles.
    const home = `http://127.0.0.1:${port}/`;
    await send("Page.navigate", { url: home });
    await until(() => evaluate(`document.body?.dataset.shell === "rune" && !!document.querySelector("canvas[data-rune-canvas]")`), "the Rune home");
    const tiles = await evaluate(`alchemiiShell.tiles()`);
    assert.ok(tiles.length >= 1, "the home menu lists the site's titles");
    // The page never loads again: this mark stays until the end.
    await evaluate(`window.__mark = "${Math.random()}"`);
    const mark = await evaluate("window.__mark");
    await delay(1500);
    await shot("1-home");
    console.log(`home: Rune home with ${tiles.length} tile(s), first ${JSON.stringify(tiles[0].name)}`);

    // Positions follow menu.rs at 1280×800 (u = min(w/1280, h/795)).
    const u = Math.min(width / 1280, height / 795);
    const dock = height - 177 * u;
    const top = (dock - 536 * u) / 2;
    const left = width / 2 - 550 * u;
    // Add a game holds the first place; the titles follow it.
    const tile = slot => [left + (slot % 4) * 279 * u + 132 * u, top + Math.floor(slot / 4) * 169 * u + 77 * u];
    if (adding) {
        // The page's picker gets the disc.
        await click(...tile(0));
        await until(() => evaluate(`alchemiiShell.tiles().some(tile => tile.detail.includes("kept in this browser"))`),
            "the added disc kept in OPFS", 180_000);
        const where = await evaluate(`JSON.parse(localStorage.getItem("alchemii-added"))[0].where`);
        assert.equal(where, "opfs");
        console.log("add: the disc went in through Add a game and is kept in OPFS");
    }

    // 2. The Remote starts the first tile: a move shows the focus ring on it, A opens its
    // page, and A again presses Start (focused first there, else found by moving).
    await until(() => evaluate("__remote.opened && !!__remote.oninputreport"), "the menu holding the Remote", 10_000);
    // The Remote's D-pad moves the focus ring.
    await remote(RIGHT);
    await remote(LEFT);
    await shot("2a-ring");
    // A phone Remote points: Rune's hand cursor follows it, and A opens the tile under it,
    // then presses Start on the title's page.
    const link = await until(() => evaluate("alchemiiShell.state().phone.url"), "the home's phone room", 20_000);
    const phone = await scriptedPhone(link);
    try {
        phone.point(...tile(1));
        await until(() => evaluate(`getComputedStyle(document.getElementById("remote-cursor")).display === "block"`), "the hand cursor on the pointer", 10_000)
            .catch(async error => { throw new Error(`${error.message}\ninputs ${await evaluate("JSON.stringify([document.hasFocus(), alchemiiShell.inputs().remotes, alchemiiShell.state().phone.peers])")}`); });
        await until(() => evaluate(`document.getElementById("remote-cursor").style.backgroundImage.includes("blob:")`), "Rune's hand image on the cursor", 10_000);
        await shot("2b-pointer");
        await phone.press(A);
        await delay(600);
        await shot("2-game-page");
        phone.point(width / 2 + 265 * u, height / 2 + 283 * u);
        await delay(300);
        await phone.press(A);
        await until(() => evaluate(`!!document.getElementById("game")`), "the game frame started by the pointer", 10_000);
    } finally {
        phone.stop();
    }
    console.log("Remote: the D-pad moved the focus; the phone Remote's pointer moved the hand cursor, A opened the tile and pressed Start");
    const first = await evaluate(`document.getElementById("game").title`);
    await until(async () => await status() === "Running", "the game running", 120_000);
    await until(() => evaluate(`${G}.querySelector("#display")?.dataset.shell === "rune"`), "the shell over the game");
    await until(async () => await fields() > 300, "300 fields", 120_000);
    await until(() => evaluate(`getComputedStyle(document.getElementById("veil")).opacity === "0"`), "the fade in", 5_000);
    await shot("3-running");
    const box = await evaluate(`(() => { const r = ${G}.querySelector("#gpu-screen:not([hidden]), #screen:not([hidden])").getBoundingClientRect(); return [r.width, r.height]; })()`);
    assert.ok(box[0] >= width - 2 || box[1] >= height - 2, `the game fills the window (${box})`);
    // An idle overlay draws nothing while the game runs, nor does the menu under it.
    const presents = `runePresents + document.getElementById("game").contentWindow.runePresents`;
    const before = await evaluate(presents);
    await delay(3000);
    const idle = await evaluate(presents) - before;
    assert.ok(idle <= 2, `the idle shells presented ${idle} frames in 3 s`);
    console.log(`launch: ${JSON.stringify(first)} fills the window, ${await fields()} fields, ${idle} Rune presents in 3 s`);

    // 3. The Remote's HOME opens HOME: the game pauses under the dimmed overlay; B closes it.
    await until(() => evaluate("__remote.opened"), "the title page holding the Remote", 10_000);
    await remote(HOME);
    await until(async () => await status() === "Paused", "the game paused");
    await delay(700);
    const paused = await fields();
    await delay(1500);
    assert.ok(await fields() - paused <= 1, "no fields while HOME is open");
    await shot("4-home-open");
    await remote(B);
    await until(async () => await status() === "Running", "B closes HOME");
    console.log(`HOME: the Remote's HOME opened it, paused at ${paused} fields; B resumes`);

    // 4. HOME → Wii Menu with the Remote (the first press shows the focus there, A presses it):
    // the frame goes, the menu returns.
    await remote(HOME);
    await until(async () => await status() === "Paused", "paused again");
    await remote(RIGHT);
    await remote(A);
    await until(() => evaluate(`!document.getElementById("game")`), "back on the Wii Menu", 30_000);
    await until(() => evaluate(`getComputedStyle(document.getElementById("veil")).opacity === "0"`), "the fade in", 5_000);
    await delay(500);
    await shot("5-menu-again");
    console.log("HOME: the Remote's Wii Menu returns to the home menu");

    // 5. A second game, by mouse this time: its tile (second, after the one just played), Start.
    const second = tiles.length > 1 ? 1 : 0;
    await click(...tile(1 + second));
    await delay(500);
    await click(width / 2 + (144 + 121) * u, height / 2 + 252 * u + 31 * u);
    await until(() => evaluate(`!!document.getElementById("game")`), "the second game's frame", 10_000);
    const name = await evaluate(`document.getElementById("game").title`);
    await until(async () => await status() === "Running", "the second game running", 180_000);
    await until(async () => await fields() > 120, "fields in the second game", 120_000);
    await shot("6-second-game");
    assert.equal(await evaluate("window.__mark"), mark, "the home page never reloaded");
    console.log(`second game: ${JSON.stringify(name)} running, ${await fields()} fields, same page`);
    console.log("rune-shell-check: passed");
} finally {
    ws?.close();
    await close();
    server.kill();
}
