// Times a window of a recorded route in Chrome against a served single-title web build.
//
//   node scripts/chrome-route.mjs --url http://127.0.0.1:8123/ --disc disc.iso \
//     --script route.txt --from 4500 --to 5000 [--chrome path] [--json out.json] \
//     [--served 1] [--flags "extra Chrome switches"] [--headed 1] [--profile out.json [--profile-interval-us 200]]
//
// --smoothness 1 records individual machine intervals ending at --from + 1 through --to.
// With --paced 1 it also reports Chrome Viz display gaps over that time (not physical scanout).
// Use a dedicated display. Tracing adds overhead, so use the same options for both builds.
//
// --input-field N --input-frames frames.json --paced 1 --json control.json
// uses a capture of the same route to identify VI cycles. Records successful canvas
// shows from N-4 through N+24. Repeat with a single changed Remote event at
// N and --compare-input control.json to measure first changed show (zero based).
// Use --to >= N+60. This diagnostic adds GPU work. Exclude it from timings.
//
// --profile samples every worker the page starts (machine, graphics) from --from to --to with the
// V8 sampling profiler and writes their profiles to one JSON file, keyed by worker script name.
// Profiling slows the run, so a profiled run's timings are diagnostic only.
//
// On Linux the script also samples the proportional set size (PSS) of every Chrome process,
// about once a second, and reports the peak and the window average per process type. PSS splits
// shared pages between the processes that map them, so the totals add up.
//
// Run it with Node 22 or later and a local Chrome or Chromium. It uses no browser packages.
// The page is driven like a person would drive it: the disc image and input script go into
// the file inputs, the run defaults to unpaced, and the mode is Play. The result's `mode` is the mode the
// worker reports once running. The disc must be a plain image, or with --served 1 the one that
// `alchemii serve --disc` offers for a title of a multi-title site, which may be compressed. The
// URL is then the title's page.
//
// The page posts guest fields and worker-elapsed seconds about every 500 ms. The window rate
// interpolates the worker clock at exactly `--from` and `--to` between those samples, so it
// does not depend on when a sample happened to land. The script also reports host wall time
// from navigation to `--to`, which includes module compile and boot.
import { holdServedStart, resetRouteSaves, wasmCacheBytes } from "./chrome-launch.mjs";
import { firstChange, observeCanvas } from "./chrome-input.mjs";
import { gpuFailure, observeFields, smoothness } from "./chrome-smoothness.mjs";
import { startChrome } from "./chrome-session.mjs";
import { existsSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const args = {};
for (let i = 2; i < process.argv.length; i += 2) args[process.argv[i].replace(/^--/, "")] = process.argv[i + 1];
const served = args.served === "1";
for (const key of ["url", ...(served ? [] : ["disc"]), "script", "from", "to"]) {
    if (!args[key]) throw new Error(`--${key} is required`);
}
const from = Number(args.from), to = Number(args.to);
const timeoutMs = Number(args.timeout ?? 900) * 1000;
const chrome = args.chrome ?? process.env.ALCHEMII_CHROME ?? "google-chrome-stable";

const paced = args.paced === "1";
const inputField = Number(args["input-field"]);
if (args["input-field"] && (!paced || !Number.isInteger(inputField) || inputField < 4 || to < inputField + 60)) {
    throw new Error("--input-field needs a paced run with four preceding and 60 following fields");
}
if (args["compare-input"] && !inputField) throw new Error("--compare-input requires --input-field");
let inputFrames;
if (inputField) {
    if (!args["input-frames"]) throw new Error("--input-field requires --input-frames frames.json");
    inputFrames = JSON.parse(readFileSync(args["input-frames"], "utf8"))
        .slice(inputField - 4, inputField + 25).map(({ number, time }) => ({ number, time }));
    if (inputFrames.length !== 29 || inputFrames.some(({ number, time }, i) =>
        number !== inputField - 4 + i || !Number.isSafeInteger(time))) {
        throw new Error("Capture must include numbered frames from N-4 through N+24");
    }
}
const measure = paced || args.smoothness === "1";
const checkGpu = measure;
if (checkGpu && !(Number.isInteger(from) && Number.isInteger(to) && from >= 0 && from < to)) {
    throw new Error("GPU diagnostics need an increasing integer field window");
}
// TMPDIR can point at a build cache on ZFS. Keep Chrome's Wasm cache writes
// off that volume on Linux, where /tmp is normally a tmpfs on the benchmark host.
const sharedProfile = args["route-profile"];
const launch = args.launch ?? "cold";
if (!["cold", "warm"].includes(launch) || (launch === "warm" && !sharedProfile)) {
    throw new Error("Use chrome_compare.py --warm to prepare the cold profile first");
}
// Only reset saves in a disposable profile prepared by this driver. Consume
// the marker before starting Chrome so a failed replay cannot become a third visit.
const marker = sharedProfile && join(sharedProfile, "alchemii-cold-launch");
if (launch === "warm") {
    if (!existsSync(marker) || readFileSync(marker, "utf8") !== args.url) {
        throw new Error("Warm launch requires a completed cold run on this URL");
    }
    rmSync(marker);
    rmSync(join(sharedProfile, "DevToolsActivePort"), { force: true });
} else if (sharedProfile && readdirSync(sharedProfile).length) {
    throw new Error("Cold launch requires an empty temporary profile");
}
const flags = (args.flags ?? process.env.ALCHEMII_CHROME_FLAGS ?? "").split(" ").filter(Boolean);
if (flags.includes("--ozone-platform=wayland") && flags.includes("--enable-features=Vulkan")
    && !flags.some(flag => flag.startsWith("--use-angle="))) {
    flags.push("--use-angle=vulkan");
}
const { browser, profile, close } = startChrome(chrome, [
    // On Linux, headless Chrome cannot create the WebGPU swap-chain image without ANGLE on Vulkan.
    ...(args.headed ? [] : ["--headless=new"]), "--enable-unsafe-webgpu", "--ignore-gpu-blocklist",
    "--remote-debugging-port=0", "--no-first-run", "--disable-background-networking",
    "--no-proxy-server", "--disable-background-timer-throttling",
    "--disable-renderer-backgrounding", "--autoplay-policy=no-user-gesture-required",
    ...flags,
], { sharedProfile, directory: process.platform === "linux" ? "/tmp" : tmpdir() });
let browserLog = "";
let gpuError;
browser.stderr.on("data", chunk => {
    const log = browserLog + chunk;
    gpuError ??= gpuFailure(log);
    browserLog = log.slice(-8000);
});

let ws, next = 0;
const pending = new Map();
function send(method, params = {}, sessionId) {
    const id = ++next;
    return new Promise((ok, fail) => {
        pending.set(id, { ok, fail });
        ws.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
    });
}
// With --profile, the page's workers (attached below) are sampled between --from and --to.
const workers = new Map();
const consoleLines = [];
async function evaluate(expression) {
    const result = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text);
    return result.result.value;
}
async function until(test, what, timeout = 120_000) {
    const deadline = Date.now() + timeout;
    while (Date.now() < deadline) {
        try { const value = await test(); if (value) return value; } catch (error) {
            if (!/context|navigat/i.test(error.message)) throw error;
        }
        await delay(50);
    }
    throw new Error(`timed out waiting for ${what}`);
}
async function setFile(selector, path) {
    const { root } = await send("DOM.getDocument");
    const { nodeId } = await send("DOM.querySelector", { nodeId: root.nodeId, selector });
    await send("DOM.setFileInputFiles", { nodeId, files: [resolve(path)] });
}

// PSS in MB of each process under the browser, summed by Chrome process type, or null off Linux.
function chromeMemory() {
    if (!existsSync("/proc/self/smaps_rollup")) return null;
    const children = new Map();
    for (const entry of readdirSync("/proc")) {
        if (!/^\d+$/.test(entry)) continue;
        try {
            const stat = readFileSync(`/proc/${entry}/stat`, "utf8");
            const parent = Number(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[1]);
            if (!children.has(parent)) children.set(parent, []);
            children.get(parent).push(Number(entry));
        } catch { /* the process exited */ }
    }
    const totals = {};
    const stack = [browser.pid];
    while (stack.length) {
        const pid = stack.pop();
        stack.push(...(children.get(pid) ?? []));
        try {
            const pss = Number(/^Pss:\s+(\d+)/m.exec(readFileSync(`/proc/${pid}/smaps_rollup`, "utf8"))[1]) / 1024;
            const type = /--type=([\w-]+)/.exec(readFileSync(`/proc/${pid}/cmdline`, "utf8"))?.[1] ?? "browser";
            totals[type] = (totals[type] ?? 0) + pss;
        } catch { /* the process exited */ }
    }
    totals.total = Object.values(totals).reduce((a, b) => a + b, 0);
    return totals;
}

const status = () => evaluate(`document.querySelector("#status")?.textContent ?? ""`);

let exitCode = 0, output;
try {
    const portFile = join(profile, "DevToolsActivePort");
    await until(() => existsSync(portFile) && readFileSync(portFile, "utf8").includes("\n"), "Chrome DevTools port", 30_000);
    const port = readFileSync(portFile, "utf8").split("\n")[0];
    const tabs = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
    ws = new WebSocket(tabs.find(tab => tab.type === "page").webSocketDebuggerUrl);
    const errors = [];
    const events = [];
    let tracing = false, finishTrace, graphicsChecked = false;
    const traceDone = new Promise(resolve => { finishTrace = resolve; });
    ws.onmessage = event => {
        const message = JSON.parse(event.data);
        if (message.id && pending.has(message.id)) {
            const { ok, fail } = pending.get(message.id);
            pending.delete(message.id);
            message.error ? fail(new Error(message.error.message)) : ok(message.result);
        } else if (message.method === "Tracing.dataCollected") {
            for (const { name, ts, tts } of message.params.value) {
                if (name === "Display::FrameDisplayed" || name.startsWith("alchemii-")) events.push({ name, ts, tts });
            }
        } else if (message.method === "Tracing.tracingComplete") {
            finishTrace(message.params);
        } else if (message.method === "Target.attachedToTarget") {
            const { sessionId, targetInfo } = message.params;
            workers.set(sessionId, targetInfo.url);
            if (checkGpu || args["worker-console"]) send("Runtime.enable", {}, sessionId).catch(() => {});
            async function resume() {
                try {
                    if (inputField && targetInfo.url.includes("graphics-worker")) {
                        const probe = await send("Runtime.evaluate", {
                            expression: `addEventListener("message", () => (${observeCanvas})(${JSON.stringify(inputFrames)}), { once: true })`,
                        }, sessionId);
                        if (probe.exceptionDetails) throw new Error(probe.exceptionDetails.exception?.description ?? probe.exceptionDetails.text);
                    }
                    if (measure && targetInfo.url.includes("machine-worker")) {
                        const probe = await send("Runtime.evaluate", {
                            expression: `(${observeFields})(${from}, ${to})`,
                        }, sessionId);
                        if (probe.exceptionDetails) throw new Error(probe.exceptionDetails.exception?.description ?? probe.exceptionDetails.text);
                    }
                } finally {
                    await send("Runtime.runIfWaitingForDebugger", {}, sessionId);
                }
            }
            resume().catch(error => errors.push(error.message));
        } else if (message.method === "Runtime.consoleAPICalled" && ["error", "warning"].includes(message.params.type)) {
            if (message.params.args[0]?.value === "alchemii-gpu-error") {
                gpuError ??= message.params.args[1]?.value || "uncaptured WebGPU error";
            }
            if (args["worker-console"] && message.sessionId) console.error(`worker: ${message.params.args.map(arg => arg.value ?? arg.description ?? "").join(" ")}`);
            consoleLines.push(message.params.args.map(arg => arg.value ?? arg.description ?? "").join(" ").slice(0, 500));
        } else if (message.method === "Runtime.exceptionThrown") {
            errors.push(message.params.exceptionDetails.exception?.description ?? message.params.exceptionDetails.text);
        }
    };
    await new Promise((ok, fail) => { ws.onopen = ok; ws.onerror = fail; });
    await send("Runtime.enable");
    await send("DOM.enable");
    if (checkGpu || args.profile || args["worker-console"]) {
        await send("Target.setAutoAttach", { autoAttach: true, waitForDebuggerOnStart: measure, flatten: true });
    }

    if (launch === "warm") await resetRouteSaves(args.url, send, until, evaluate);
    const navigated = performance.now();
    const url = new URL(args.url);
    if (args.capture === "selected") url.searchParams.set("capture", "selected");
    if (served) await holdServedStart(url, send);
    await send("Page.navigate", { url: url.href });
    await until(() => evaluate(`document.readyState === "complete" && !document.querySelector("#play-mode").disabled`),
        "page settings");
    if (!served) await setFile("#disc", args.disc);
    await setFile("#script", args.script);
    // By default the script replays in a live run: the selected mode (Play), no frame hashes, no
    // capture limit. With --capture 1 the run is a capture, as acceptance runs are: the worker then
    // applies Exact settings and every field is hashed. Pages from before live scripted runs only
    // accept a script inside a capture, so time those with --capture 1 on both sides. With
    // --capture selected the capture keeps the selected mode (pages that support ?capture=selected).
    // The field box caps at 3,600; a cycle limit makes it a capture with no field cap instead.
    await evaluate(`(() => {
        const cycles = document.querySelector("#cycles");
        cycles.value = ${args.capture ? `String(${to + 600} * 13000000)` : `""`};
        document.querySelector("#unpaced").checked = ${!paced};
        const progressive = document.querySelector("#progressive");
        if (${args.progressive !== undefined} && progressive.checked !== ${args.progressive === "1"}) {
            progressive.checked = ${args.progressive === "1"};
            progressive.dispatchEvent(new Event("change"));
        }
        const mode = document.querySelector("#play-mode");
        if (mode.value !== "play") { mode.value = "play"; mode.dispatchEvent(new Event("change")); }
        return mode.value;
    })()`);
    const selected = await evaluate(`document.querySelector("#play-mode").value`);
    if (selected !== "play") throw new Error(`mode is ${selected}, not play`);
    await until(() => evaluate(`!document.querySelector("#start").disabled`), "start button");
    async function startTrace() {
        await send("Tracing.start", {
            categories: paced ? "-*,blink.user_timing,viz" : "-*,blink.user_timing",
            transferMode: "ReportEvents",
        });
        tracing = true;
    }
    if (measure && from < 500) await startTrace();
    if (served) await evaluate("window.alchemiiDriverStart = true");
    const pressed = performance.now() - navigated;
    await evaluate(`document.querySelector("#start").click()`);

    const samples = [];
    const memory = [];
    let lastMemory = 0;
    let last = -1;
    let reachedTo;
    let profiling = false;
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
        const sample = await evaluate(`(() => {
            const d = document.querySelector("#stats").dataset;
            return d.fields === undefined ? null : { fields: +d.fields, elapsed: +d.elapsed, fallback: +d.fallback, wasmBytes: +(d.memoryBytes ?? 0), gpuWaitMs: +(d.gpuWaitMs ?? 0), gpuCopyWaitMs: +(d.gpuCopyWaitMs ?? 0), gpuCopyReads: +(d.gpuCopyReads ?? 0) };
        })()`);
        // Reading smaps for every Chrome process can disturb the tail being measured.
        if (!measure && Date.now() - lastMemory >= 1000) {
            lastMemory = Date.now();
            const mb = chromeMemory();
            if (mb) memory.push({ fields: last, ...mb });
        }
        if (sample && sample.fields !== last) {
            last = sample.fields;
            if (checkGpu && !graphicsChecked && last > 0) {
                // The page can report WebGPU even when the swap chain rejects every texture.
                const worker = [...workers].find(([, url]) => url.includes("graphics-worker"));
                if (!worker) throw new Error("no WebGPU graphics worker");
                const probe = await send("Runtime.evaluate", {
                    expression: `(() => {
                        const prototype = GPUCanvasContext.prototype;
                        const get = prototype.getCurrentTexture;
                        prototype.getCurrentTexture = function() {
                            const { device } = this.getConfiguration();
                            device.addEventListener("uncapturederror",
                                event => console.error("alchemii-gpu-error", event.error.message), { once: true });
                            prototype.getCurrentTexture = get;
                            return get.call(this);
                        };
                    })()`,
                }, worker[0]);
                if (probe.exceptionDetails) throw new Error(probe.exceptionDetails.exception?.description ?? probe.exceptionDetails.text);
                graphicsChecked = true;
            }
            if (measure && !tracing && last >= from - 500) await startTrace();
            samples.push({ ...sample, host: (performance.now() - navigated) / 1000 });
            if (args.profile && !profiling && sample.fields >= from) {
                profiling = true;
                for (const session of workers.keys()) {
                    await send("Profiler.enable", {}, session);
                    await send("Profiler.setSamplingInterval", { interval: Number(args["profile-interval-us"] ?? 200) }, session);
                    await send("Profiler.start", {}, session);
                }
            }
            if (sample.fields >= to) { reachedTo = samples.at(-1); break; }
        }
        const text = await status();
        if (checkGpu && errors.length) throw new Error(errors.join("\n"));
        if (/error|failed|stopped|Capture complete/i.test(text) && !(sample && sample.fields >= to)) {
            const notice = await evaluate(`document.querySelector("#notice")?.textContent ?? ""`);
            throw new Error(`run ended at field ${last}, before field ${to}: ${text}${notice ? ` (${notice})` : ""}`);
        }
        await delay(100);
    }
    if (!reachedTo) throw new Error(`no field ${to} within ${timeoutMs / 1000} s`);
    if (tracing) {
        await send("Tracing.end");
        if ((await traceDone).dataLossOccurred) throw new Error("Chrome lost trace events");
    }
    if (profiling) {
        const profiles = {};
        for (const [session, url] of workers) {
            profiles[url.split("/").pop() || session] = (await send("Profiler.stop", {}, session)).profile;
        }
        writeFileSync(args.profile, JSON.stringify(profiles));
    }

    // Worker seconds at an exact field, interpolated between the samples on either side.
    const at = (field, key = "elapsed") => {
        const after = samples.findIndex(s => s.fields >= field);
        if (after <= 0) throw new Error(`no sample before field ${field}`);
        const a = samples[after - 1], b = samples[after];
        return a[key] + (b[key] - a[key]) * (field - a.fields) / (b.fields - a.fields);
    };
    // Machine-worker time spent blocked on the graphics worker inside the window.
    const windowed = key => +(at(to, key) - at(from, key)).toFixed(1);
    const timing = measure ? smoothness(events, from, to, paced) : null;
    const seconds = timing?.window_s ?? at(to) - at(from);
    const result = {
        window_s: +seconds.toFixed(3),
        fields_per_s: +((to - from) / seconds).toFixed(2),
        from, to,
        load_to_end_s: +reachedTo.host.toFixed(3),
        fallback: samples.at(-1).fallback,
        samples: samples.length,
        page_errors: errors,
        status: await status(),
        mode: await evaluate(`document.querySelector("#play-mode").value`),
        notice: await evaluate(`document.querySelector("#notice")?.textContent ?? ""`),
        renderer: (await evaluate(`document.querySelector("#stats").textContent`)).split(" · ")[0],
        chrome: (await send("Browser.getVersion")).product,
        window_gpu_wait_ms: windowed("gpuWaitMs"),
        window_gpu_copy_wait_ms: windowed("gpuCopyWaitMs"),
        window_gpu_copy_reads: windowed("gpuCopyReads"),
        wasm_memory_mb: +(samples.at(-1).wasmBytes / 2 ** 20).toFixed(1),
        graphics_wasm_memory_mb: +(Number(await evaluate(
            `document.querySelector("#stats").dataset.graphicsMemoryBytes ?? 0`)) / 2 ** 20).toFixed(1),
    };
    const stats = await evaluate(`({ ...document.querySelector("#stats").dataset })`);
    if (memory.length) {
        const types = Object.keys(memory.at(-1)).filter(type => type !== "fields");
        const inWindow = memory.filter(m => m.fields >= from);
        const round = value => +value.toFixed(1);
        result.memory_mb = Object.fromEntries(types.map(type => [type, {
            peak: round(Math.max(...memory.map(m => m[type] ?? 0))),
            window_mean: inWindow.length ? round(inWindow.reduce((a, m) => a + (m[type] ?? 0), 0) / inWindow.length) : null,
        }]));
    }
    if (measure) {
        result.smoothness = timing;
        const startup = await evaluate(`({ ...document.querySelector("#startup")?.dataset })`);
        // Includes the module cache lookup and transfer on a miss.
        if (startup.compileMs !== undefined) result.compile_ms = Number(startup.compileMs);
        // From opening the page to the first frame the machine delivered, which can be black.
        if (startup.firstFrameMs !== undefined) result.first_frame_ms = +(pressed + Number(startup.firstFrameMs)).toFixed(1);
        for (const [session, url] of workers) {
            if (!url.includes("machine-worker")) continue;
            const probe = await send("Runtime.evaluate", {
                expression: "globalThis.alchemiiInstantiateMs", returnByValue: true,
            }, session);
            if (probe.result.value !== undefined) result.instantiate_ms = probe.result.value;
        }
    }
    if (inputField) {
        const graphics = [...workers].find(([, url]) => url.includes("graphics-worker"));
        if (!graphics) throw new Error("No graphics worker for input probe");
        const probe = await send("Runtime.evaluate", {
            expression: "globalThis.readCanvasProbe()", awaitPromise: true, returnByValue: true,
        }, graphics[0]);
        if (probe.exceptionDetails) throw new Error(probe.exceptionDetails.exception?.description ?? probe.exceptionDetails.text);
        const shows = probe.result.value;
        if (shows?.length !== inputFrames.length || shows.some((show, i) => show.number !== inputFrames[i].number)) {
            throw new Error("Incomplete canvas probe");
        }
        result.shows = shows;
        if (args["compare-input"]) {
            const control = JSON.parse(readFileSync(args["compare-input"], "utf8"));
            result.response = firstChange(control.shows, shows, inputField);
        }
    }
    if (gpuError) throw new Error(gpuError);
    if (checkGpu) {
        if (result.renderer !== "WebGPU") throw new Error("GPU diagnostics require WebGPU");
        if (errors.length) throw new Error(errors.join("\n"));
    }
    output = { result, stats, ...(measure ? { events } : {}), trace: samples, memory_trace: memory };
} catch (error) {
    console.error(`chrome-route: ${error.message}`);
    for (const line of consoleLines.slice(-10)) console.error(`console: ${line}`);
    if (browserLog) console.error(browserLog.split("\n").slice(-15).join("\n"));
    exitCode = 1;
} finally {
    await close(() => {
        if (output) {
            const { result, ...detail } = output;
            if (sharedProfile && launch === "cold") writeFileSync(marker, args.url);
            result.launch = launch;
            result.wasm_cache_bytes = wasmCacheBytes(profile);
            console.log(JSON.stringify(result));
            if (args.json) writeFileSync(args.json, JSON.stringify({ ...result, ...detail }, null, 1));
        }
    });
}
process.exit(exitCode);
