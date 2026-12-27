// Runs one capture of a served single-title web build in Chrome and saves its capture files.
//
//   node capture-check.mjs <url> <disc> <out-dir> <exact|play> <fields> <cycles> [script]
//
// The page is driven as a person would: the disc goes into the file input, the field and cycle
// limits into the capture boxes, and Start is pressed. An `exact` capture runs with the page's
// Exact capture settings; a `play` capture keeps Play (`?capture=selected`). When the capture
// completes, "Save capture files" is pressed and the files it saves are written to <out-dir>
// under their kind (frames.json, audio.json, report.json). The script prints one JSON line with
// the renderer the page selected ("gpu" or "software") and, for the GPU renderer, how many
// guest reads waited for a pending copy's readback (`copy_reads`).
//
// With ALCHEMII_SERVED=1 the disc is the one the site's server offers for the title page at <url>.
//
// Run it with Node 22 or later and a local Chrome or Chromium (ALCHEMII_CHROME). Extra Chrome
// switches come from ALCHEMII_CHROME_FLAGS; ALCHEMII_CHROME_HEADED=1 runs a headed browser (on
// Linux, headless Chrome may not create a WebGPU swap-chain image).
import { holdServedStart } from "../../../../scripts/chrome-launch.mjs";
import { gpuFailure } from "../../../../scripts/chrome-smoothness.mjs";
import { startChrome } from "../../../../scripts/chrome-session.mjs";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const [url, disc, out, mode, fields, cycles, script] = process.argv.slice(2);
if (!cycles || !["exact", "play"].includes(mode)) {
    throw new Error("usage: capture-check.mjs <url> <disc> <out-dir> <exact|play> <fields> <cycles> [script]");
}
const served = process.env.ALCHEMII_SERVED === "1";
const chrome = process.env.ALCHEMII_CHROME ?? "google-chrome-stable";
mkdirSync(out, { recursive: true });
const stderr = join(out, "chrome.stderr.log");
writeFileSync(stderr, "");
const { browser, profile, close } = startChrome(chrome, [
    ...(process.env.ALCHEMII_CHROME_HEADED === "1" ? [] : ["--headless=new"]),
    "--enable-unsafe-webgpu", "--ignore-gpu-blocklist", "--remote-debugging-port=0",
    "--no-first-run", "--disable-background-networking", "--no-proxy-server",
    "--disable-background-timer-throttling", "--disable-renderer-backgrounding",
    ...(process.env.ALCHEMII_CHROME_FLAGS ?? "").split(" ").filter(Boolean),
]);
setTimeout(() => { console.error("capture-check: not finished after 30 min, stopped"); process.exit(1); }, 30 * 60_000).unref();
let browserLog = "";
let gpuError;
browser.stderr.on("data", chunk => {
    writeFileSync(stderr, chunk, { flag: "a" });
    const log = browserLog + chunk;
    gpuError ??= gpuFailure(log);
    browserLog = log.slice(-8000);
});

let ws, next = 0;
const pending = new Map();
function send(method, params = {}) {
    const id = ++next;
    return new Promise((ok, fail) => {
        pending.set(id, { ok, fail });
        ws.send(JSON.stringify({ id, method, params }));
    });
}
async function evaluate(expression) {
    const result = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text);
    return result.result.value;
}
async function until(test, what, timeout = 120_000) {
    const deadline = Date.now() + timeout;
    while (Date.now() < deadline) {
        if (gpuError) throw new Error(gpuError);
        try { const value = await test(); if (value) return value; } catch (error) {
            if (!/context|navigat/i.test(error.message)) throw error;
        }
        await delay(100);
    }
    throw new Error(`timed out waiting for ${what}`);
}

let exitCode = 0;
try {
    const portFile = join(profile, "DevToolsActivePort");
    await until(() => existsSync(portFile) && readFileSync(portFile, "utf8").includes("\n"), "Chrome DevTools port", 30_000);
    const port = readFileSync(portFile, "utf8").split("\n")[0];
    const tabs = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
    ws = new WebSocket(tabs.find(tab => tab.type === "page").webSocketDebuggerUrl);
    const errors = [];
    ws.onmessage = event => {
        const message = JSON.parse(event.data);
        if (message.id && pending.has(message.id)) {
            const { ok, fail } = pending.get(message.id);
            pending.delete(message.id);
            message.error ? fail(new Error(message.error.message)) : ok(message.result);
        } else if (message.method === "Runtime.exceptionThrown") {
            errors.push(message.params.exceptionDetails.exception?.description ?? message.params.exceptionDetails.text);
        }
    };
    await new Promise((ok, fail) => { ws.onopen = ok; ws.onerror = fail; });
    await send("Runtime.enable");
    await send("DOM.enable");
    await send("Page.enable");
    // Saved files are kept in the page instead of going to the download directory.
    await send("Page.addScriptToEvaluateOnNewDocument", { source: `
        window.__saved = {};
        const blobs = new Map();
        const create = URL.createObjectURL;
        URL.createObjectURL = function (blob) {
            const url = create.call(URL, blob);
            blobs.set(url, blob);
            return url;
        };
        const click = HTMLAnchorElement.prototype.click;
        HTMLAnchorElement.prototype.click = function () {
            const blob = this.download && blobs.get(this.href);
            if (!blob) return click.call(this);
            window.__saved[this.download] = blob;
        };
    ` });
    const page = new URL(url);
    if (mode === "play") page.searchParams.set("capture", "selected");
    if (served) await holdServedStart(page, send);
    await send("Page.navigate", { url: page.href });
    await until(() => evaluate(`document.readyState === "complete" && !document.querySelector("#play-mode").disabled`),
        "page settings");
    const { root } = await send("DOM.getDocument");
    if (!served) {
        const { nodeId } = await send("DOM.querySelector", { nodeId: root.nodeId, selector: "#disc" });
        await send("DOM.setFileInputFiles", { nodeId, files: [resolve(disc)] });
    }
    if (script) {
        const input = await send("DOM.querySelector", { nodeId: root.nodeId, selector: "#script" });
        await send("DOM.setFileInputFiles", { nodeId: input.nodeId, files: [resolve(script)] });
    }
    const selected = await evaluate(`(() => {
        // Long route checks exceed the interactive capture control's upper bound.
        document.querySelector("#fields").removeAttribute("max");
        document.querySelector("#fields").value = ${JSON.stringify(fields)};
        document.querySelector("#cycles").value = ${JSON.stringify(cycles)};
        const mode = document.querySelector("#play-mode");
        if (mode.value !== ${JSON.stringify(mode)}) { mode.value = ${JSON.stringify(mode)}; mode.dispatchEvent(new Event("change")); }
        return mode.value;
    })()`);
    if (selected !== mode) throw new Error(`mode is ${selected}, not ${mode}`);
    await until(() => evaluate(`!document.querySelector("#start").disabled`), "start button");
    if (served) await evaluate("window.alchemiiDriverStart = true");
    await evaluate(`document.querySelector("#start").click()`);
    await until(async () => {
        const status = await evaluate(`document.querySelector("#status").textContent`);
        if (/error|failed|stopped/i.test(status)) throw new Error(`capture ended: ${status}`);
        return status === "Capture complete" && await evaluate(`!document.querySelector("#capture").disabled`);
    }, "the capture", 600_000);
    const renderer = await evaluate(`document.querySelector("#stats").dataset.renderer`);
    // Reads of a pending GPU copy that waited for the graphics worker's readback.
    const copyReads = Number(await evaluate(`document.querySelector("#stats").dataset.gpuCopyReads ?? 0`));
    await evaluate(`document.querySelector("#capture").click()`);
    const names = await until(() => evaluate(`(() => {
        const names = Object.keys(window.__saved);
        return names.some(name => name.endsWith("-report.json")) ? names : null;
    })()`), "the capture files", 30_000);
    // A whole route's audio can exceed the DevTools message limit. Chunk the
    // bytes, preserving UTF-8 even when a character spans two chunks.
    const chunk = 1 << 20;
    for (const name of names) {
        const blob = `window.__saved[${JSON.stringify(name)}]`;
        const size = await evaluate(`${blob}.size`);
        const file = join(out, name.slice(name.lastIndexOf("-") + 1));
        writeFileSync(file, "");
        for (let at = 0; at < size; at += chunk) {
            if (gpuError) throw new Error(gpuError);
            const data = await evaluate(`new Promise((resolve, reject) => {
                const reader = new FileReader();
                reader.onload = () => resolve(reader.result.split(",")[1]);
                reader.onerror = () => reject(reader.error);
                reader.readAsDataURL(${blob}.slice(${at}, ${at + chunk}));
            })`);
            writeFileSync(file, Buffer.from(data, "base64"), { flag: "a" });
        }
    }
    if (gpuError) throw new Error(gpuError);
    const notice = await evaluate('document.querySelector("#notice").textContent');
    console.log(JSON.stringify({ renderer, notice, copy_reads: copyReads, files: names.length, page_errors: errors }));
} catch (error) {
    console.error(`capture-check: ${error.message}`);
    if (browserLog) console.error(browserLog.split("\n").slice(-15).join("\n"));
    exitCode = 1;
} finally {
    await close();
}
// Chrome may report an allocation failure while its final messages drain.
if (!exitCode && gpuError) {
    console.error(`capture-check: ${gpuError}`);
    exitCode = 1;
}
process.exit(exitCode);
