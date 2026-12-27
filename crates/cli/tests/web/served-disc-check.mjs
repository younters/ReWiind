// Run with Node 22+ and a local Chromium executable. No browser packages or network downloads.
import assert from "node:assert/strict";
import { startChrome } from "../../../../scripts/chrome-session.mjs";
import {
    createReadStream, existsSync, readFileSync, renameSync, writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { join, resolve, sep } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { INPUT_ENTRY_BYTES } from "../../web/shared.mjs";

const [mode, base, extra, pickerFile, log] = process.argv.slice(2);
const chromium = process.env.ALCHEMII_CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const { profile, close } = startChrome(chromium, [
    ...(process.env.ALCHEMII_CHROME_HEADED === "1" ? [] : ["--headless=new"]),
    ...(process.env.ALCHEMII_CHROME_FLAGS ?? "").split(" ").filter(Boolean),
    "--enable-unsafe-webgpu", "--remote-debugging-port=0",
    "--no-first-run", "--disable-background-networking", "--no-proxy-server",
    "--host-resolver-rules=MAP alchemii-cross.test 127.0.0.1",
]);

setTimeout(() => { console.error("served-disc-check: not finished after 15 min, stopped"); process.exit(1); }, 15 * 60_000).unref();
async function until(test, description, timeout = 40_000) {
    const deadline = Date.now() + timeout;
    do {
        try {
            const result = await test();
            if (result) return result;
        } catch (error) {
            if (!/context|navigat/i.test(error.message)) throw error;
        }
        await delay(100);
    } while (Date.now() < deadline);
    throw new Error(`Timed out waiting for ${description}`);
}

let ws;
let next = 0;
const pending = new Map();
let network = [];
let chooser = false;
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

async function navigate(url) {
    await send("Page.navigate", { url });
    await until(() => evaluate(`location.href === ${JSON.stringify(url)} && document.readyState === "complete"`), url);
}

async function catalog(url) {
    return (await fetch(new URL("site.json", url))).json();
}

async function tile(url, title) {
    await navigate(url);
    network = [];
    chooser = false;
    const selector = JSON.stringify(`#grid a[data-key="${title.key}"]`);
    await until(() => evaluate(`!!document.querySelector(${selector})`), `${title.code} tile`);
    await evaluate(`document.querySelector(${selector}).click()`);
    await until(() => evaluate(`document.querySelector("#id")?.textContent === ${JSON.stringify(title.code)}`), "title page");
}

async function firstField() {
    try {
        return await until(() => evaluate(`(() => {
            const status = document.querySelector("#status")?.textContent;
            if (/failed|stopped/i.test(status)) throw Error(status);
            const field = +document.querySelector("#startup")?.dataset?.firstFrameMs;
            return status === "Running" && field;
        })()`), "first rendered field", 100_000);
    } catch (error) {
        const state = await evaluate(`document.querySelector('#status')?.textContent + ' / ' +
            document.querySelector('#notice')?.textContent + ' / ' + document.querySelector('#startup')?.textContent`);
        throw new Error(`${error.message}: ${state}`);
    }
}

async function automatic(url, title) {
    await tile(url, title);
    const ms = await firstField();
    assert(network.some(response => response.status === 206 && response.url.endsWith(`/__alchemii/disc/${title.key}`)));
    assert(!chooser && await evaluate(`[...document.querySelectorAll('input[type=file]')].every(input => !input.files.length)`));
    console.log(`${title.code}: direct launch, first field ${Math.round(ms)} ms`);
}

async function changeSettings(changes) {
    await evaluate(`(() => {
        const editor = document.querySelector("#settings");
        editor.value = JSON.stringify({ ...JSON.parse(editor.value), ...${JSON.stringify(changes)} });
        document.querySelector("#apply").click();
    })()`);
}

async function waitForRun(after) {
    try {
        await until(() => evaluate(`window.alchemiiTestRuns > ${after}`), "new machine run");
    } catch (error) {
        const status = await evaluate(`document.querySelector("#status").textContent`);
        throw new Error(`${error.message}: ${status}`);
    }
}

async function runReport() {
    await evaluate(`window.alchemiiTestReport = undefined; window.alchemiiTestWorker.postMessage({ type: "report" })`);
    return until(() => evaluate("window.alchemiiTestReport"), "machine run report");
}

async function settingsRetry() {
    const runs = await evaluate("window.alchemiiTestRuns");
    await changeSettings({ play: true, dsp_silent: true });
    await until(() => evaluate(`document.querySelector("#status").textContent === "play-audio conflicts with dsp_silent"`), "settings error");
    assert(await evaluate(`!document.querySelector("#start").disabled && !document.querySelector("#disc").files.length`));
    await changeSettings({ dsp_silent: false });
    await until(() => evaluate(`window.alchemiiTestSettings.dsp_silent === false &&
        !document.querySelector("#start").disabled`), "settings correction");
    await evaluate(`document.querySelector("#start").click()`);
    await waitForRun(runs);
    // The report is queued behind Start, including any unintended second boot.
    await runReport();
    assert.equal(await evaluate("window.alchemiiTestRuns"), runs + 1, "settings retry boots once");
    assert(!chooser);
    console.log("Served disc: corrected settings and retried Start without selecting a file");
}

async function displayRestart() {
    const form = '#display-settings';
    const renderer = () => evaluate(`document.querySelector("#stats").dataset.renderer`);
    const press = label => evaluate(`(() => {
        const button = [...document.querySelectorAll("${form} button")].find(button => button.textContent === ${JSON.stringify(label)});
        if (!button) throw new Error("no ${form} button " + ${JSON.stringify(label)});
        button.click();
    })()`);
    const pick = (name, value) => evaluate(`(() => {
        const select = document.querySelector('${form} [name="${name}"]');
        select.value = ${JSON.stringify(JSON.stringify(value))};
        select.dispatchEvent(new Event("change"));
    })()`);
    const open = async () => {
        await evaluate(`document.querySelector("#open-display-settings").click()`);
        await until(() => evaluate(`document.querySelector("${form}").open`), "in-game display form");
    };
    const gpu = (await renderer()) === "gpu";
    await open();
    // Spec 06 acceptance 8: only supported choices, with the reason beside the rest.
    const choices = await evaluate(`(() => {
        const option = (name, value) => [...document.querySelector('${form} [name="' + name + '"]').options]
            .find(option => option.value === JSON.stringify(value));
        return {
            two: option("msaa", 2).disabled && /1 or 4/.test(option("msaa", 2).textContent),
            eight: option("msaa", 8).disabled,
            four: !option("msaa", 4).disabled,
            pack: document.querySelector('${form} [name="texture_pack"]').disabled,
            dump: document.querySelector('${form} [name="texture_dump"]').disabled,
            reason: document.querySelector("${form}").textContent.includes("no texture pack folder"),
        };
    })()`);
    assert(choices.pack && choices.dump && choices.reason, "texture controls are disabled with a reason");
    if (gpu) assert(choices.two && choices.eight && choices.four, "WebGPU offers 1 and 4 samples only");
    else console.log("Display form: no WebGPU adapter, restart checked on the software renderer only");
    if (!gpu) {
        await press("Cancel");
        return;
    }
    let runs = await evaluate("window.alchemiiTestRuns");
    await pick("renderer", "software");
    await press("Apply and restart");
    await until(() => evaluate(`document.querySelector("${form}").textContent.includes("Restarting while the game is saving")`),
        "restart confirmation");
    await press("Keep playing");
    assert.equal(await evaluate("window.alchemiiTestRuns"), runs, "cancel does not restart");
    assert.equal(await renderer(), "gpu", "the running renderer is unchanged until confirmed");
    await press("Apply and restart");
    await press("Restart from boot");
    await until(() => evaluate(`!document.querySelector("${form}").open`), "display form closes");
    await waitForRun(runs);
    await until(async () => (await renderer()) === "software", "software renderer after restart");
    // Restore the automatic renderer, which restarts again.
    runs = await evaluate("window.alchemiiTestRuns");
    await open();
    await pick("renderer", null);
    await press("Apply and restart");
    await press("Restart from boot");
    await waitForRun(runs);
    await until(async () => (await renderer()) === "gpu", "automatic renderer after restart");
    console.log("Display form: unsupported choices disabled, restart confirmed, cancelled and applied");
}

async function executionMode(paired) {
    let runs = await evaluate("window.alchemiiTestRuns");
    await changeSettings({ play: false, fast: true, fast_dsp_quantum: 1 });
    await waitForRun(runs);
    assert.equal(await evaluate(`document.querySelector("#play-mode").value`), "custom");
    const custom = await runReport();
    assert(custom.fast.depth && custom.fast.idle);
    assert(!custom.fast.float);
    assert.equal(custom.play_display, undefined);

    runs = await evaluate("window.alchemiiTestRuns");
    await evaluate(`(() => {
        const mode = document.querySelector("#play-mode");
        mode.value = "exact";
        mode.dispatchEvent(new Event("change"));
    })()`);
    await waitForRun(runs);
    assert.equal(await evaluate(`document.querySelector("#play-mode").value`), "exact");
    const exact = await runReport();
    assert.equal(exact.fast, undefined);
    assert.equal(exact.play_display, undefined);
    assert.equal(await evaluate('document.querySelector("#progressive").checked'), false);
    assert.equal(await evaluate(`JSON.parse(document.querySelector("#settings").value).fast`), false);
    assert.equal(await evaluate(`JSON.parse(document.querySelector("#settings").value).fast_dsp_quantum`), undefined);

    // 05 §10.2.2 requires the v2 module for the entire Play preset.
    assert.equal(await evaluate(`document.querySelector('#play-mode [value="play"]').disabled`), !paired);
    if (paired) {
        runs = await evaluate("window.alchemiiTestRuns");
        await changeSettings({ play: true, fast: true });
        await waitForRun(runs);
        assert.equal(await evaluate(`document.querySelector("#play-mode").value`), "play");
        const play = await runReport();
        assert(play.fast.play_audio && !play.fast.depth);
        assert.equal(play.fast.float, true);
        assert.deepEqual(play.play_display, { cable_type: 1, progressive: true });
        assert.equal(await evaluate('document.querySelector("#progressive").checked'), true);
    } else {
        runs = await evaluate("window.alchemiiTestRuns");
        await changeSettings({ play: true });
        await waitForRun(runs);
        assert.equal(await evaluate(`document.querySelector("#play-mode").value`), "exact");
        assert.equal((await runReport()).fast, undefined);
    }

    await evaluate(`(() => {
        window.alchemiiTestReport = undefined;
        document.querySelector("#cycles").value = 1000000;
        document.querySelector("#start").click();
    })()`);
    const capture = await until(() => evaluate(`document.querySelector("#status").textContent === "Capture complete"
        && window.alchemiiTestReport`), "exact capture report");
    assert.equal(capture.fast, undefined);
    assert.equal(await evaluate("window.alchemiiTestMode"), "exact");
    console.log(`${paired ? "Dual" : "Single"} module: available modes and exact capture match machine reports`);
}

async function progressiveControl() {
    const checked = () => evaluate('document.querySelector("#progressive").checked');
    const boot = async () => (await runReport()).play_display;
    assert(await evaluate(`(async () => {
        const { progressiveScan, machineSettings } = await import(new URL("./shared.mjs", location.href));
        return [undefined, false, true].every(progressiveDefault => {
            const title = { progressiveDefault, pal: true };
            return progressiveScan(title, { play: true })
                && !progressiveScan(title, { play: false })
                && machineSettings(title, { progressive_scan: true }).hardware.video_mode === 1;
        });
    })()`));
    // executionMode ended with an exact capture. Settings changes restart the
    // last run, including its capture limits and forced Exact mode. Start a live
    // run before inspecting the Play hardware selected at boot.
    let runs = await evaluate("window.alchemiiTestRuns");
    await evaluate(`document.querySelector("#cycles").value = ""; document.querySelector("#start").click()`);
    await waitForRun(runs);
    runs = await evaluate("window.alchemiiTestRuns");
    await changeSettings({
        play: true, progressive_scan: true,
        hardware: { cable_type: 0, progressive: false, video_mode: 1 },
    });
    await waitForRun(runs);
    assert.deepEqual(await boot(), { cable_type: 0, progressive: false });
    assert.equal(await checked(), false);
    for (const progressive of [true, false]) {
        runs = await evaluate("window.alchemiiTestRuns");
        await evaluate('document.querySelector("#progressive").click()');
        await waitForRun(runs);
        assert.deepEqual(await boot(), { cable_type: 1, progressive });
        assert.equal(await checked(), progressive);
        const settings = await evaluate("window.alchemiiTestSettings");
        assert.deepEqual(settings.hardware, { cable_type: 1, progressive, video_mode: 1 });
        assert.equal(settings.progressive_scan, undefined);
    }
    const url = await evaluate("location.href");
    await navigate("about:blank");
    await navigate(url);
    await waitForRun(0);
    assert.deepEqual(await boot(), { cable_type: 1, progressive: false });
    assert.equal(await checked(), false);
    // Leave the dual build in play with defaults for the retry check.
    runs = await evaluate("window.alchemiiTestRuns");
    await changeSettings({ hardware: null });
    await waitForRun(runs);
    assert.deepEqual(await boot(), { cable_type: 1, progressive: true });
    console.log("Progressive control preserves hardware settings across restarts and reload");
}

async function compileRetry(url, title, root) {
    const path = join(root, "titles", title.key, "alchemii-game-play.wasm");
    const files = [path, path + ".br", path + ".gz"].filter(existsSync);
    const moved = [];
    try {
        for (const file of files) {
            renameSync(file, file + ".fixture");
            moved.push(file);
        }
        // Exercise compilation failure without disabling disc access under umask 0002.
        writeFileSync(path, "invalid wasm", { flag: "wx", mode: 0o644 });
        await tile(url, title);
        await until(() => evaluate(`document.querySelector("#status").textContent.includes("magic word")`), "wasm compile error");
        assert(await evaluate(`!document.querySelector("#start").disabled && !document.querySelector("#disc").files.length`));
    } finally {
        for (const file of moved) renameSync(file + ".fixture", file);
    }
    await evaluate(`document.querySelector("#start").click()`);
    await firstField();
    assert(!chooser);
    console.log("Served disc: retried Start after transient Wasm compile failure");
}

async function pointerMapping() {
    // Mouse events use CSS pixels. Check the actual input block at several positions
    // in the visible picture, including with a height-constrained HiDPI viewport.
    const positions = [
        ...[0, 0.5, 1].flatMap(x => [0, 0.5, 1].map(y => [x, y])),
        [0.125, 0.375], [0.875, 0.625], [0.0625, 0.8125], [0.6875, 0.0625],
    ];
    const margins = [[-0.01, 0.5], [1.01, 0.5], [0.5, -0.01], [0.5, 1.01]];
    for (const [width, height, deviceScaleFactor] of [[1280, 900, 1], [1000, 430, 2], [440, 900, 2]]) {
        await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor, mobile: false });
        const points = await evaluate(`(() => {
            const screen = document.querySelector("canvas:not([hidden])");
            const rect = screen.getBoundingClientRect();
            const bytes = window.alchemiiTestInput;
            const remote = 4 * ${INPUT_ENTRY_BYTES};
            const input = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
            const move = (x, y) => {
                screen.dispatchEvent(new PointerEvent("pointermove", {
                    clientX: rect.left + x * rect.width, clientY: rect.top + y * rect.height,
                }));
                return [bytes[remote + 3], input.getFloat32(remote + 5, true),
                    input.getFloat32(remote + 9, true)];
            };
            const points = ${JSON.stringify(positions)}.map(([x, y]) => move(x, y));
            const transitions = ${JSON.stringify(margins)}.map(([x, y]) => [
                move(x, y)[0], move(0.5, 0.5),
            ]);
            screen.dispatchEvent(new PointerEvent("pointerleave"));
            return { ratio: rect.width / rect.height, left: bytes[remote + 3], points, transitions };
        })()`);
        assert(Math.abs(points.ratio - 4 / 3) < 0.01, "the picture fills the canvas at 4:3");
        assert.equal(points.left, 0, "leaving the picture clears pointing");
        for (const [missing, returned] of points.transitions) {
            assert.equal(missing, 0, "host margins clear pointing");
            assert.deepEqual(returned, [1, 0.5, 0.5], "pointing resumes over the picture");
        }
        for (const [index, [present, x, y]] of points.points.entries()) {
            const [u, v] = positions[index];
            assert.equal(present, 1);
            assert.deepEqual([x, y], [u, v],
                `pointer at ${width}×${height} (DPR ${deviceScaleFactor})`);
        }
    }
    await send("Emulation.clearDeviceMetricsOverride");
}

async function picker(url, title) {
    await tile(url, title);
    await until(() => evaluate(`document.querySelector("#status").textContent.startsWith("Choose or drop")`), "picker fallback");
    assert(!network.some(response => response.status === 206 && response.url.includes("/__alchemii/disc/")));
    const { root } = await send("DOM.getDocument");
    const { nodeId } = await send("DOM.querySelector", { nodeId: root.nodeId, selector: "#disc" });
    assert(nodeId);
    await send("DOM.setFileInputFiles", { nodeId, files: [resolve(pickerFile)] });
    assert(await firstField());
    console.log(`${title.code}: picker fallback on ${url}`);
}

async function directoryPicker(url, title) {
    await tile(url, title);
    await until(() => evaluate(`document.querySelector("#status").textContent.startsWith("Choose or drop")`), "directory picker");
    // The missing-disc response can arrive before persistent settings have loaded.
    await until(() => evaluate(`!document.querySelector("#open-display-settings").disabled`), "settings ready");
    await evaluate(`document.querySelector("#open-display-settings").click()`);
    await until(() => evaluate(`document.querySelector("#display-settings").open`), "display form");
    await evaluate(`(() => {
        const renderer = document.querySelector('#display-settings [name="renderer"]');
        // The second visit in the same origin reloads the saved preference.
        // An unchanged form correctly has no pending edit to apply.
        if (renderer.value === JSON.stringify("software")) {
            [...document.querySelectorAll("#display-settings button")].find(button => button.textContent === "Cancel").click();
            return;
        }
        renderer.value = JSON.stringify("software");
        renderer.dispatchEvent(new Event("change"));
        [...document.querySelectorAll("#display-settings button")].find(button => button.textContent === "Apply").click();
    })()`);
    await until(() => evaluate(`!document.querySelector("#display-settings").open`), "save software renderer");
    await evaluate(`document.querySelector("#open-display-settings").click()`);
    await until(() => evaluate(`document.querySelector("#display-settings").open`), "reopen saved preferences");
    assert.equal(await evaluate(`JSON.parse(document.querySelector('#display-settings [name="renderer"]').value)`), "software");
    await evaluate(`document.querySelector("#display-settings").close()`);
    const { root } = await send("DOM.getDocument");
    const { nodeId } = await send("DOM.querySelector", { nodeId: root.nodeId, selector: "#directory" });
    await send("DOM.setFileInputFiles", { nodeId, files: [resolve(pickerFile)] });
    await firstField();
}

async function calibrationFlow(title) {
    const click = id => evaluate(`document.getElementById(${JSON.stringify(id)}).click()`);
    const visible = id => evaluate(`!document.getElementById(${JSON.stringify(id)}).hidden`);
    const stage = text => until(() => evaluate(`document.querySelector("#pointer-prompt").textContent.includes(${JSON.stringify(text)})`), text);
    const key = (type, code) => evaluate(`document.activeElement.dispatchEvent(new KeyboardEvent(${JSON.stringify(type)}, {
        code: ${JSON.stringify(code)}, bubbles: true,
    }))`);
    const mouse = (type, x, y, button, buttons) => evaluate(`(() => {
        const screen = document.querySelector("canvas:not([hidden])");
        const rect = screen.getBoundingClientRect();
        screen.dispatchEvent(new PointerEvent(${JSON.stringify(type)}, {
            clientX: rect.left + ${x} * rect.width, clientY: rect.top + ${y} * rect.height,
            button: ${button}, buttons: ${buttons},
        }));
    })()`);
    const reticleAt = (x, y) => evaluate(`(() => {
        const r = document.querySelector("#pointer-reticle").getBoundingClientRect();
        const c = document.querySelector("canvas:not([hidden])").getBoundingClientRect();
        return Math.abs(r.x + r.width/2 - c.x - ${x} * c.width) < 1
            && Math.abs(r.y + r.height/2 - c.y - ${y} * c.height) < 1;
    })()`);
    const mask = () => evaluate(`window.alchemiiTestInput[4 * ${INPUT_ENTRY_BYTES} + 1]`);
    const updated = () => evaluate(`window.alchemiiTestFields`);
    const guestImage = () => evaluate(`document.querySelector("canvas:not([hidden])").toDataURL()`);
    const recording = async () => {
        await evaluate(`window.alchemiiTestRecording = undefined; document.querySelector("#record").click()`);
        return until(() => evaluate(`window.alchemiiTestRecording`), "input recording");
    };
    await directoryPicker(base, title);
    await until(async () => (await updated()) > 1, "guest canvas painted");
    const beforeOverlay = await guestImage();
    await click("pause");
    await until(() => evaluate(`!!document.querySelector("#menu-calibrate-pointer")`), "calibrate menu action");
    await click("menu-calibrate-pointer");
    await stage("1 of 2");
    assert(await reticleAt(0.25, 0.25));
    assert.equal(await guestImage(), beforeOverlay, "host reticle and prompts stay out of the guest capture");
    const frames = await updated();
    await until(async () => (await updated()) > frames, "guest keeps presenting during sampling");
    assert.equal(await evaluate(`document.querySelector("canvas:not([hidden])").style.cursor`), "none");

    await mouse("pointerdown", -0.01, 0.4, 0, 1);
    await mouse("pointerup", -0.01, 0.4, 0, 0);
    await mouse("pointerdown", 0.15, 0.4, 2, 2);
    await mouse("pointerup", 0.15, 0.4, 2, 0);
    await stage("1 of 2");
    await key("keydown", "KeyX");
    await mouse("pointerdown", 0.15, 0.4, 0, 1);
    await stage("2 of 2");
    await mouse("pointerup", 0.15, 0.4, 0, 0);
    await send("Emulation.setDeviceMetricsOverride", { width: 1020, height: 590, deviceScaleFactor: 2, mobile: false });
    await until(() => reticleAt(0.75, 0.75), "reticle follows resized picture");
    await mouse("pointerdown", 0.65, 0.90, 0, 1);
    await stage("check the guest cursor tip");
    assert(await reticleAt(0.5, 0.5));
    assert.equal(await mask(), 0);
    await click("pointer-save");
    await until(() => visible("game-menu"), "paused menu after save");
    assert.equal(await evaluate(`document.querySelector("#status").textContent`), "Paused");
    await click("menu-resume");
    await mouse("pointermove", 0.95, 0.95, -1, 1);
    assert.equal(await mask(), 0);
    await mouse("pointerup", 0.95, 0.95, 0, 0);
    await key("keyup", "KeyX");
    const fields = await updated();
    await until(async () => (await updated()) > fields + 2, "corrected input sampled");
    const beforeButtons = await recording();
    assert.match(beforeButtons, /remote 1 - .* picture-extended/);
    assert(!/remote 1 [AB]+ /.test(beforeButtons), beforeButtons);
    await key("keydown", "KeyX");
    await mouse("pointerdown", 0.95, 0.95, 0, 1);
    assert.equal(await mask(), 12);
    await key("keyup", "KeyX");
    await mouse("pointerup", 0.95, 0.95, 0, 0);

    const saved = await evaluate(`JSON.parse(document.querySelector("#settings").value).pointer_calibrations[0]`);
    assert.equal(saved.disc_id, title.code);
    for (const [field, expected] of Object.entries({ centre_x: 544.8, span_x: 328, centre_y: 259.2, span_y: 328 })) {
        assert(Math.abs(saved[field] - expected) < 0.3, `${field}: ${saved[field]}`);
    }
    await click("pause");
    await click("menu-calibrate-pointer");
    await stage("1 of 2");
    await key("keydown", "Escape");
    await until(() => visible("game-menu"), "Escape cancels and pauses");
    assert.deepEqual(await evaluate(`JSON.parse(document.querySelector("#settings").value).pointer_calibrations[0]`), saved);

    await click("export");
    const archive = await until(() => evaluate(`window.alchemiiTestArchive`), "storage export");
    const other = new URL(base);
    other.hostname = other.hostname === "localhost" ? "127.0.0.1" : "localhost";
    await directoryPicker(other.href, title);
    assert(await evaluate(`!JSON.parse(document.querySelector("#settings").value).pointer_calibrations`));
    await evaluate(`(() => {
        const input = document.querySelector("#import");
        const files = new DataTransfer();
        files.items.add(new File([Uint8Array.from(${JSON.stringify(archive)})], "storage.bin"));
        input.files = files.files;
        input.dispatchEvent(new Event("change"));
    })()`);
    await waitForRun(1);
    assert.deepEqual(await evaluate(`JSON.parse(document.querySelector("#settings").value).pointer_calibrations[0]`), saved);
    // A new page in the same origin reloads the effective row from OPFS.
    await directoryPicker(other.href, title);
    assert.deepEqual(await evaluate(`JSON.parse(document.querySelector("#settings").value).pointer_calibrations[0]`), saved);
    await mouse("pointermove", .95, .95, -1, 0);
    const reloaded = await updated();
    await until(async () => (await updated()) > reloaded + 2, "reloaded fit sampled");
    assert.match(await recording(), /picture-extended/);
    await click("pause");
    await click("menu-reset-pointer-calibration");
    await until(() => evaluate(`JSON.parse(document.querySelector("#settings").value).pointer_calibrations.length === 0`), "reset stored entry");
    await click("menu-resume");
    await mouse("pointermove", 0.90, 0.90, -1, 0);
    const resetFields = await updated();
    await until(async () => (await updated()) > resetFields + 2, "generic input sampled");
    assert.match(await recording(), /remote 1 - 0.9 0.9 .* picture(?:\n|$)/);
    assert.equal((await runReport()).automatic_pointer_calibration, undefined);
    await click("pause");
    assert(await evaluate(`document.querySelector("#menu-auto-calibrate-pointer") !== null`), "play mode always offers it");
    const runs = await evaluate("window.alchemiiTestRuns");
    // The retired opt-in key in an old settings file changes nothing.
    await changeSettings({ play: true, automatic_pointer_calibration: false });
    await waitForRun(runs);
    await click("pause");
    await until(() => evaluate(`document.querySelector("#menu-auto-calibrate-pointer") !== null`), "play mode action");
    assert.equal((await runReport()).automatic_pointer_calibration, undefined);
    await click("menu-auto-calibrate-pointer");
    await stage("The game's pointer now moves by itself");
    await stage("Measuring cursor positions");
    assert.equal(await evaluate(`document.querySelector("canvas:not([hidden])").style.cursor`), "none");
    const beforeProbeSample = await updated();
    await until(async () => (await updated()) > beforeProbeSample + 2, "guest samples probe input");
    assert.match(await recording(), /remote 1 - 0.2 0.22 .* picture(?:\n|$)/);
    await key("keydown", "Escape");
    await until(() => visible("game-menu"), "Escape cancels probes and pauses");
    assert.match(await evaluate(`document.querySelector("#pointer-mapping").textContent`), /Generic/);
    const diagnostics = (await runReport()).automatic_pointer_calibration;
    assert.equal(diagnostics.attempts, 1);
    assert.equal(diagnostics.cancellations, 1);
    assert.equal(diagnostics.training_hover_entries, 0);
    console.log("Browser calibration, input gating, resize, recording and storage transfer passed");
}

async function listen(handler) {
    const server = createServer(handler);
    await new Promise((resolve, reject) => {
        server.on("error", reject);
        server.listen(0, "127.0.0.1", resolve);
    });
    return server;
}

async function security(url, title) {
    const target = new URL(`/__alchemii/disc/${title.key}`, url).href;
    const outsider = await listen((_req, res) => res.writeHead(200, { "Content-Type": "text/html" }).end("<!doctype html><title>Other origin</title>"));
    const port = outsider.address().port;
    const refused = () => readFileSync(log, "utf8").split("\n")
        .filter(line => line.includes("HTTP refusal: disc access headers") && line.includes(title.key.slice(0, 48))).length;
    try {
        for (const host of ["localhost", "alchemii-cross.test"]) {
            const other = `http://${host}:${port}/`;
            await navigate(other);
            const before = refused();
            const targetJS = JSON.stringify(target);
            for (const fetchMode of ["cors", "no-cors"]) {
                for (const custom of [false, true]) {
                    assert(await evaluate(`(async () => {
                        let response;
                        try {
                            response = await fetch(${targetJS}, {
                                mode: ${JSON.stringify(fetchMode)}, cache: "no-store",
                                headers: ${JSON.stringify({ Range: "bytes=0-0", ...(custom ? { "Alchemii-Disc": "1" } : {}) })},
                            });
                        } catch { return true; }
                        return response.type === "opaque" && !response.headers.get("content-range")
                            && !response.headers.get("content-length") && !(await response.arrayBuffer()).byteLength;
                    })()`), `${host} ${fetchMode} custom=${custom}`);
                }
            }
            for (const tag of ["video", "img"]) {
                assert(await evaluate(`new Promise(resolve => {
                    const media = document.createElement(${JSON.stringify(tag)});
                    media.onerror = () => resolve(true);
                    media.onload = media.onloadedmetadata = () => resolve(false);
                    setTimeout(() => resolve(false), 5000);
                    media.src = ${targetJS};
                    document.body.append(media);
                })`), `${host} <${tag}>`);
            }
            network = [];
            await evaluate(`setTimeout(() => location.assign(${targetJS}), 0)`);
            await until(() => network.some(response => response.url === target && response.status === 403), "refused top-level navigation");
            assert(!network.some(response => response.url === target && response.status === 206));
            await until(() => refused() - before >= 7, `server refusals for all seven ${host} attempts`, 5_000);
            console.log(`${host}: cross-origin fetch, video, img and top-level navigation refused`);
        }
    } finally {
        outsider.close();
    }
}

try {
    const devtoolsFile = join(profile, "DevToolsActivePort");
    await until(() => existsSync(devtoolsFile), "Chromium startup");
    const [port] = readFileSync(devtoolsFile, "utf8").split("\n");
    const tabs = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
    ws = new WebSocket(tabs.find(tab => tab.type === "page").webSocketDebuggerUrl);
    await new Promise((ok, fail) => {
        ws.addEventListener("open", ok, { once: true });
        ws.addEventListener("error", fail, { once: true });
    });
    ws.addEventListener("message", ({ data }) => {
        const message = JSON.parse(data);
        if (message.id) {
            const call = pending.get(message.id);
            pending.delete(message.id);
            if (message.error) call.reject(new Error(message.error.message));
            else call.resolve(message.result);
        } else if (message.method === "Network.responseReceived") {
            network.push(message.params.response);
        } else if (message.method === "Page.fileChooserOpened") {
            chooser = true;
        }
    });
    await send("Page.enable");
    await send("Page.addScriptToEvaluateOnNewDocument", { source: `
        const workerPost = Worker.prototype.postMessage;
        Worker.prototype.postMessage = function (data, ...args) {
            if (data.type === "setup") {
                window.alchemiiTestInput = new Uint8Array(data.input);
                window.alchemiiTestWorker = this;
                window.alchemiiTestRuns = 0;
                window.alchemiiTestFields = 0;
                this.addEventListener("message", ({ data }) => {
                    if (data.type === "running") {
                        window.alchemiiTestRuns++;
                        window.alchemiiTestMode = data.mode;
                    }
                    if (data.type === "settings") window.alchemiiTestSettings = data.settings;
                    if (data.type === "field") window.alchemiiTestFields++;
                    if (data.type === "archive") window.alchemiiTestArchive = Array.from(data.data);
                    if (data.type === "capture" && data.kind === 7) {
                        window.alchemiiTestRecording = new TextDecoder().decode(data.data);
                    }
                    if (data.type === "capture" && data.kind === 4) {
                        window.alchemiiTestReport = JSON.parse(new TextDecoder().decode(data.data));
                    }
                });
            }
            return workerPost.call(this, data, ...args);
        };
    ` });
    await send("Page.setInterceptFileChooserDialog", { enabled: true });
    await send("Network.enable");

    const titles = await catalog(base);
    if (mode === "calibration") {
        await calibrationFlow(titles[0]);
    } else if (mode === "pointer") {
        await picker(base, titles[0]);
        await pointerMapping();
        console.log("Chromium pointer matrix and margin transitions passed");
    } else if (mode === "demo") {
        for (const title of titles) await automatic(base, title);
        await pointerMapping();
    } else {
        const [first, second] = titles;
        await automatic(base, first);
        await pointerMapping();
        await settingsRetry();
        await displayRestart();
        await executionMode(true);
        await progressiveControl();
        await picker(base, second);
        await executionMode(false);
        const alternate = new URL(base);
        alternate.hostname = "127.0.0.1";
        await compileRetry(alternate.href, first, extra);
        const server = await listen((req, res) => {
            const path = new URL(req.url, "http://localhost").pathname;
            const root = resolve(extra);
            const file = resolve(root, "." + (path === "/" ? "/index.html" : path));
            if (!file.startsWith(root + sep) || !existsSync(file)) {
                res.writeHead(404).end();
                return;
            }
            const mime = { html: "text/html", mjs: "text/javascript", json: "application/json", wasm: "application/wasm" }[file.split(".").pop()];
            res.writeHead(200, {
                "Content-Type": mime ?? "application/octet-stream",
                "Cross-Origin-Opener-Policy": "same-origin",
                "Cross-Origin-Embedder-Policy": "require-corp",
            });
            createReadStream(file).pipe(res);
        });
        try {
            await picker(`http://localhost:${server.address().port}/`, second);
        } finally {
            server.close();
        }
        await security(base, first);
    }
} finally {
    ws?.close();
    await close();
}
