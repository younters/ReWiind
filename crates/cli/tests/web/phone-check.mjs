// Phone remote check (spec 06b section 6). Run with Node 22+ and a local Chromium:
//   node phone-check.mjs <alchemii executable> <site directory>
// Serves the site with `--phone`, opens a title page and the phone page from its QR link in
// headless Chromium, and checks that the phone joins, connects directly over WebRTC, that its
// buttons, pointer and motion reach the title's shared input block, and that its layout sets
// Remote 1's extension (spec 06 section 7.1).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { INPUT_ENTRY_BYTES } from "../../web/shared.mjs";

const [alchemii, site, path = "/"] = process.argv.slice(2);
// ALCHEMII_PHONE_TITLE=1: `path` is a title page whose disc the default library serves; wait for
// the title to run before connecting the phone.
const title = !!process.env.ALCHEMII_PHONE_TITLE;
const chromium = process.env.ALCHEMII_CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const scratch = mkdtempSync(join(tmpdir(), "alchemii-phone-"));
const port = 18_000 + Math.floor(Math.random() * 2000);
const children = [];
const cleanup = () => {
    for (const child of children) child.kill("SIGKILL");
    try {
        rmSync(scratch, { recursive: true, force: true, maxRetries: 5 });
    } catch { /* the browser may still be writing its profile */ }
};
process.on("exit", cleanup);
// A DevTools command that is never answered would wait for ever; the exit ends Chrome and the server.
const limit = title ? 360 : 120;
setTimeout(() => {
    console.error(`phone-check: not finished after ${limit} s, stopped`);
    process.exit(1);
}, limit * 1000);

const pages = [];
async function until(test, description, timeout = 20_000) {
    const deadline = Date.now() + timeout;
    let last;
    do {
        try {
            const result = await test();
            if (result) return result;
        } catch (error) {
            last = error;
        }
        await delay(100);
    } while (Date.now() < deadline);
    const logs = pages.map(page => page.logs.join("\n")).join("\n---\n");
    throw new Error(`Timed out waiting for ${description}${last ? `: ${last.message}` : ""}\n${logs}`);
}

const server = spawn(alchemii, [
    "serve", site, "--port", String(port), "--phone", "--phone-port", String(port + 1),
    ...(title ? [] : ["--storage", join(scratch, "storage")]),
], { stdio: ["ignore", "pipe", "inherit"] });
children.push(server);
let serverOutput = "";
server.stdout.on("data", chunk => { serverOutput += chunk; });
await until(() => serverOutput.includes("Phone remotes: on"), "alchemii serve --phone");

const browser = spawn(chromium, [
    "--headless=new", "--enable-unsafe-webgpu", "--remote-debugging-port=0", "--no-first-run", "--disable-background-networking",
    "--no-proxy-server", "--ignore-certificate-errors", "--autoplay-policy=no-user-gesture-required",
    // Under a HOME without a keychain macOS Chrome would wait for one for ever.
    "--use-mock-keychain",
    `--user-data-dir=${join(scratch, "profile")}`, "about:blank",
], { stdio: ["ignore", "ignore", "pipe"] });
children.push(browser);
let browserOutput = "";
browser.stderr.on("data", chunk => { browserOutput += chunk; });
const endpoint = await until(() => browserOutput.match(/DevTools listening on (ws:\/\/\S+)/)?.[1], "Chromium");
const devtools = new URL(endpoint);

// One DevTools connection per page.
async function page(url) {
    const target = await (await fetch(`http://${devtools.host}/json/new?about:blank`, { method: "PUT" })).json();
    const ws = new WebSocket(target.webSocketDebuggerUrl);
    await new Promise(resolve => ws.addEventListener("open", resolve, { once: true }));
    let next = 0;
    const pending = new Map();
    const logs = [];
    ws.addEventListener("message", ({ data }) => {
        const message = JSON.parse(data);
        if (message.id && pending.has(message.id)) {
            const { resolve, reject } = pending.get(message.id);
            pending.delete(message.id);
            if (message.error) reject(new Error(message.error.message));
            else resolve(message.result);
        } else if (message.method === "Runtime.exceptionThrown") {
            logs.push(message.params.exceptionDetails.exception?.description ?? message.params.exceptionDetails.text);
        } else if (message.method === "Runtime.consoleAPICalled") {
            logs.push(message.params.args.map(arg => arg.value ?? arg.description).join(" "));
        }
    });
    const send = (method, params = {}) => new Promise((resolve, reject) => {
        const id = ++next;
        pending.set(id, { resolve, reject });
        ws.send(JSON.stringify({ id, method, params }));
    });
    const evaluate = async expression => {
        const result = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
        if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text);
        return result.result.value;
    };
    await send("Runtime.enable");
    await send("Page.enable");
    const result = { send, evaluate, logs, close: () => ws.close() };
    pages.push(result);
    return result;
}

// The title page: capture the shared input block the page writes with Atomics.
const game = await page();
const entry = INPUT_ENTRY_BYTES;
await game.send("Page.addScriptToEvaluateOnNewDocument", { source: `
    const store = Atomics.store;
    Atomics.store = function (array, index, value) {
        if (array instanceof Uint8Array && array.length === ${8 * entry}) window.alchemiiInput = array;
        return store.call(this, array, index, value);
    };
    window.alchemiiToasts = [];
    addEventListener("DOMContentLoaded", () => {
        const toast = document.getElementById("toast");
        // One entry per notice shown: the observer sees its text and its visibility change.
        new MutationObserver(() => {
            if (!toast.hidden && toast.textContent !== window.alchemiiToasts.at(-1)) window.alchemiiToasts.push(toast.textContent);
        })
            .observe(toast, { attributes: true, childList: true });
    });` });
await game.send("Page.navigate", { url: `http://127.0.0.1:${port}${path}` });
const room = await until(() => game.evaluate(`(() => {
    const panel = document.getElementById("phone-panel");
    const link = panel?.querySelector(".phone-url")?.href;
    const qr = panel?.querySelector(".phone-qr")?.src;
    return panel && !panel.hidden && link && qr?.startsWith("data:image/svg+xml") && { link };
})()`), "the QR code on the title page");
const phoneUrl = new URL(room.link);
assert.equal(phoneUrl.protocol, "https:");
assert.equal(phoneUrl.port, String(port + 1));
assert.notEqual(phoneUrl.hostname, "127.0.0.1");
console.log(`QR link: ${phoneUrl.origin}/#…`);
if (title) {
    const started = Date.now();
    await until(() => game.evaluate(`document.getElementById("status").textContent === "Running"`), "the title to run", 180_000);
    console.log(`Title running after ${Math.round((Date.now() - started) / 1000)} s`);
}
if (process.env.ALCHEMII_PHONE_SHOTS) {
    const { writeFileSync } = await import("node:fs");
    await game.send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
    await delay(300);
    const { data } = await game.send("Page.captureScreenshot", { format: "png" });
    writeFileSync(join(process.env.ALCHEMII_PHONE_SHOTS, "title-page.png"), Buffer.from(data, "base64"));
}

// The phone page, opened from the QR link on the local network address.
const phone = await page();
await phone.send("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 3, mobile: true });
await phone.send("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 5 });
await phone.send("Page.navigate", { url: room.link });
await until(() => phone.evaluate(`document.readyState === "complete" && !!document.getElementById("go")`), "phone page");
await phone.evaluate(`document.getElementById("go").click()`);
await until(() => phone.evaluate(`document.getElementById("dot").dataset.state === "direct"`), "a direct WebRTC channel");
await until(() => game.evaluate(`document.querySelector("#phone-panel .phone-list")?.textContent.includes("direct")`), "the phone listed as direct");
const rtt = await until(() => phone.evaluate(`document.getElementById("link").textContent.match(/(\\d+) ms/)?.[1]`), "a round trip time");
console.log(`Phone connected directly, round trip ${rtt} ms`);

// Wii Remote layout: press A and check the guest's Remote 1 entry.
const remote = 4 * entry;
const readRemote = () => game.evaluate(`(() => {
    const block = window.alchemiiInput;
    if (!block) return;
    const view = new DataView(block.buffer, block.byteOffset);
    const at = ${remote};
    return {
        present: block[at], buttons: block[at + 1] | (block[at + 2] << 8), pointing: block[at + 3],
        pointer: [view.getFloat32(at + 5, true), view.getFloat32(at + 9, true)],
        motion: block[at + 24], acceleration: [0, 1, 2].map(i => view.getFloat32(at + 25 + 4 * i, true)),
        extension: block[at + 37],
    };
})()`);
await until(async () => (await readRemote())?.present === 1, "Remote 1 present");
const press = (selector, type) => phone.evaluate(`(() => {
    const element = document.querySelector(${JSON.stringify(selector)});
    const rect = element.getBoundingClientRect();
    const init = { bubbles: true, cancelable: true, pointerId: 7, pointerType: "touch", isPrimary: true,
        clientX: rect.left + rect.width / 2, clientY: rect.top + rect.height / 2 };
    element.dispatchEvent(new PointerEvent(${JSON.stringify(type)}, init));
    return true;
})()`);
await press('#remote [data-r="a"]', "pointerdown");
const pressed = await until(async () => {
    const state = await readRemote();
    return state.buttons & 0x0008 && state;
}, "A on Remote 1");
assert.equal(pressed.pointing, 1, "the phone points in the Wii Remote layout");
assert(Math.abs(pressed.pointer[0] - 0.5) < 0.01 && Math.abs(pressed.pointer[1] - 0.5) < 0.01, "pointer starts centred");
await press('#remote [data-r="a"]', "pointerup");
await until(async () => !((await readRemote()).buttons & 0x0008), "A released");

// Motion: lying flat face up reads 1 g up in the remote's frame; with its right side raised,
// the remote's X axis (to its left) points down.
const tilt = (beta, gamma, raw) => phone.evaluate(`(() => {
    const orientation = new Event("deviceorientation");
    Object.assign(orientation, { alpha: 0, beta: ${beta}, gamma: ${gamma} });
    dispatchEvent(orientation);
    const motion = new Event("devicemotion");
    Object.assign(motion, {
        accelerationIncludingGravity: { x: ${raw[0]}, y: ${raw[1]}, z: ${raw[2]} },
        acceleration: { x: 0, y: 0, z: 0 },
    });
    dispatchEvent(motion);
    return true;
})()`);
await tilt(0, 0, [0, 0, 9.80665]);
const flat = await until(async () => {
    const state = await readRemote();
    return (state.motion & 1) === 1 && Math.abs(state.acceleration[2] - 1) < 0.01 && state;
}, "flat acceleration");
assert(Math.abs(flat.acceleration[0]) < 0.01 && Math.abs(flat.acceleration[1]) < 0.01);
await tilt(0, -90, [9.80665, 0, 0]);
await until(async () => {
    const [x, y, z] = (await readRemote()).acceleration;
    return Math.abs(x + 1) < 0.01 && Math.abs(y) < 0.01 && Math.abs(z) < 0.01;
}, "rolled acceleration (right side up reads -X)");

// Turning the phone left moves the pointer left.
await tilt(0, 0, [0, 0, 9.80665]);
await phone.evaluate(`(() => {
    const target = document.querySelector('[data-action="center"]');
    const rect = target.getBoundingClientRect();
    const init = { bubbles: true, cancelable: true, pointerId: 9, clientX: rect.left + 2, clientY: rect.top + 2 };
    target.dispatchEvent(new PointerEvent("pointerdown", init));
    target.dispatchEvent(new PointerEvent("pointerup", init));
    const turn = new Event("deviceorientation");
    Object.assign(turn, { alpha: 10, beta: 0, gamma: 0 });
    dispatchEvent(turn);
    return true;
})()`);
await until(async () => (await readRemote()).pointer[0] < 0.3, "pointer moves left when the phone turns left");

// The Wii Remote layout leaves the port empty; Remote + Nunchuk plugs a Nunchuk and switching
// back unplugs it: one change each (spec 06 section 7.3).
await until(async () => (await readRemote()).extension === 1, "no extension in the Wii Remote layout");
const toastsBefore = (await game.evaluate("window.alchemiiToasts")).length;
await phone.evaluate(`document.querySelector('#menu [data-layout="nunchuk"]').click()`);
await until(async () => (await readRemote()).extension === 2, "a Nunchuk in the Remote + Nunchuk layout");
await phone.evaluate(`document.querySelector('#menu [data-layout="remote"]').click()`);
await until(async () => (await readRemote()).extension === 1, "no extension after switching back");
await delay(300);
const changes = (await game.evaluate("window.alchemiiToasts")).slice(toastsBefore);
assert.deepEqual(changes, ["Remote 1: Nunchuk plugged in", "Remote 1: Nunchuk unplugged"]);

// Optional screenshots of each layout in the orientation it is held in.
const shots = process.env.ALCHEMII_PHONE_SHOTS;
const portrait = { width: 390, height: 844, deviceScaleFactor: 2, mobile: true };
const landscape = { width: 844, height: 390, deviceScaleFactor: 2, mobile: true };
if (shots) {
    const { writeFileSync } = await import("node:fs");
    for (const [name, metrics] of [["remote", portrait], ["sideways", landscape], ["nunchuk", landscape], ["gamecube", landscape]]) {
        await phone.send("Emulation.setDeviceMetricsOverride", metrics);
        await phone.evaluate(`document.querySelector('#menu [data-layout="${name}"]').click()`);
        await delay(200);
        const { data } = await phone.send("Page.captureScreenshot", { format: "png" });
        writeFileSync(join(shots, `${name}.png`), Buffer.from(data, "base64"));
    }
}

// GameCube layout, held sideways: the buttons reach controller port 1.
await phone.send("Emulation.setDeviceMetricsOverride", landscape);
await phone.evaluate(`document.querySelector('#menu [data-layout="gamecube"]').click()`);
await press('#gamecube [data-g="b"]', "pointerdown");
await until(() => game.evaluate(`(window.alchemiiInput[1] | (window.alchemiiInput[2] << 8)) & 2`), "B on GameCube port 1");
await press('#gamecube [data-g="b"]', "pointerup");

const errors = [...game.logs, ...phone.logs].filter(line => /error|exception/i.test(line));
assert.deepEqual(errors, []);
console.log("Phone remote check passed.");
process.exit(0);
