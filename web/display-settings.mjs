const desktopOnly = "The browser has no texture pack folder or dump writer.";
const compositor = "The browser controls canvas synchronization.";
const levels = (...values) => values.map(value => [value, value === 1 ? "Off" : value + "×"]);
const controls = [
    ["renderer", "Renderer", [[null, "Automatic"], ["gpu", "GPU"], ["software", "Software"]], "The renderer is selected at boot."],
    ["scale", "Internal resolution", [1, 2, 3, 4].map(value => [value, `${value === 1 ? "Original" : value + "×"} (${640 * value}×${480 * value})`])],
    ["display_fit", "Picture size", [["fill", "Fill the window"], ["whole", "Nearest whole size"]]],
    ["display_crt", "CRT filter", [["off", "Off"], ["tv", "Living room TV"], ["monitor", "Studio monitor"], ["arcade", "Arcade"], ["scanlines", "Scanlines"]]],
    ["crt_strength", "Filter strength", [["standard", "Standard"], ["strong", "Strong"], ["light", "Light"]]],
    ["display_filter", "Picture smoothing", [["sharp-bilinear", "Sharp smooth"], ["nearest", "Sharp pixels"], ["bilinear", "Smooth"], ["spatial", "Spatial upscaling"]]],
    ["sharpness", "Sharpness", [[0.5, "0.5"]]],
    ["display_widescreen", "Widescreen", [["off", "Off"], ["aspect", "Aspect only"], ["auto", "Full"]]],
    ["widescreen_hud", "Widescreen HUD", [["center", "Centre"], ["stretch", "Stretch"]]],
    ["msaa", "Anti-aliasing (MSAA)", levels(1, 2, 4, 8)],
    ["anisotropy", "Anisotropic filtering", levels(1, 2, 4, 8, 16)],
    ["vsync", "VSync", [["default", "Default"], ["on", "On"], ["off", "Off"]]],
    ["frame_pacing", "Frame pacing", [["default", "Default"], ["guest", "Guest"], ["immediate", "Immediate"]]],
    ["pacing", "Performance pacing", [["sleep", "Off"], ["spin", "On"]]],
    ["texture_pack", "Texture pack", [["off", "Off"], ["Pack", "On"]]],
    ["texture_dump", "Texture dumping", [[false, "Off"], [true, "On"]]],
];
const defaults = Object.fromEntries(controls.map(([key, , choices]) => [key, choices[0][0]]));
const validPack = value => typeof value === "string" && /^[a-zA-Z0-9_-]{1,64}$/.test(value);
const reported = new Set();

function sanitize(values) {
    const entries = [];
    for (const [key, , choices] of controls) {
        if (!Object.hasOwn(values ?? {}, key)) continue;
        const entry = values[key];
        const valid = key === "texture_pack" ? validPack(entry)
            : key === "sharpness" ? typeof entry === "number" && entry >= 0 && entry <= 1
            : choices.some(([value]) => value === entry);
        if (valid) {
            entries.push([key, entry]);
        } else if (!reported.has(key)) {
            reported.add(key);
            console.warn("Display: ignoring invalid preference " + key);
        }
    }
    return Object.fromEntries(entries);
}

export const displayIdentity = build => typeof build.id === "string" && build.id.length === (build.channel ? 16 : 6)
    ? { disc_id: build.id, disc_number: build.discNumber, revision: build.revision }
    : undefined;
const matches = (row, id) => !!row && !!id && row.disc_id === id.disc_id
    && Number.isInteger(row.disc_number) && row.disc_number === id.disc_number
    && Number.isInteger(row.revision) && row.revision === id.revision;
const rows = settings => Array.isArray(settings?.display_overrides) ? settings.display_overrides : [];
const discValues = (settings, id) => rows(settings).findLast(row => matches(row, id))?.display;
const object = value => value && typeof value === "object" && !Array.isArray(value);
export function combineDisplayEdits(settings, id, edits) {
    const next = { ...settings };
    const apply = target => {
        for (const [key, value] of Object.entries(edits)) {
            if (value === undefined) delete target[key];
            else target[key] = value;
        }
    };
    if (!id) {
        apply(next);
        return next;
    }
    const old = rows(settings).findLast(row => matches(row, id));
    const display = object(old?.display) ? { ...old.display } : {};
    apply(display);
    next.display_overrides = rows(settings).filter(row => !matches(row, id));
    const unknown = old && Object.keys(old).some(key => !Object.hasOwn(id, key) && key !== "display");
    if (Object.keys(display).length || unknown) next.display_overrides.push({ ...old, ...id, display });
    return next;
}

export function displayUnavailable(key, value, request, gpu, capability) {
    if (key === "renderer" && value === "gpu" && !capability) return "WebGPU is unavailable for this build and canvas.";
    if (key === "vsync" && value !== "default") return compositor;
    if (key.startsWith("texture_")) return desktopOnly;
    if (key === "msaa" && [2, 8].includes(value)) return "WebGPU supports only 1 or 4 samples.";
    const full = key === "display_widescreen" && value === "auto";
    const scale = key === "scale" ? value : request.scale;
    if ((full || ["scale", "msaa", "anisotropy"].includes(key) && value > 1) && !gpu) return "Requires the GPU renderer.";
    if ((full || key === "scale" && scale > 1) &&
        Math.ceil(640 * scale * (full || request.display_widescreen === "auto" ? 4 / 3 : 1)) > capability.maxTextureSize) {
        return "The render area exceeds the WebGPU texture size limit.";
    }
    if (key === "msaa" && value > 1 && !capability.samples.includes(value)) return "The color and depth formats do not support this sample count.";
    return "";
}

export function resolveDisplay(global, settings, id, capability) {
    const inherited = sanitize(global);
    const override = sanitize(discValues(settings, id));
    const request = { ...defaults, ...inherited, ...override };
    const effective = { ...request };
    const reasons = {};
    const gpu = request.renderer !== "software" && !!capability;
    effective.renderer = gpu ? "gpu" : "software";
    if (request.renderer !== "software" && !gpu) reasons.renderer = "WebGPU is unavailable for this build and canvas.";
    if (request.vsync === "on" && request.frame_pacing === "immediate") {
        const key = !Object.hasOwn(override, "vsync") && Object.hasOwn(override, "frame_pacing") ? "vsync" : "frame_pacing";
        effective[key] = "default";
        reasons[key] = "VSync On and Immediate cannot be used together.";
    }
    const wideUnavailable = displayUnavailable("display_widescreen", request.display_widescreen,
        { ...request, scale: 1 }, gpu, capability);
    if (wideUnavailable) {
        reasons.display_widescreen = wideUnavailable;
        effective.display_widescreen = "aspect";
    }
    for (const key of ["scale", "msaa", "anisotropy", "vsync"]) {
        const reason = displayUnavailable(key, effective[key], effective, gpu, capability);
        if (!reason) continue;
        reasons[key] = reason;
        const [, , choices] = controls.find(([name]) => name === key);
        effective[key] = choices.findLast(([value]) => value <= request[key] &&
            !displayUnavailable(key, value, effective, gpu, capability))?.[0] ?? defaults[key];
    }
    effective.texture_pack = "off";
    effective.texture_dump = false;
    return { request, effective, reasons, override };
}

const fileName = "rewiind-display-settings.json";
export async function readGlobalDisplay() {
    try {
        const root = await navigator.storage.getDirectory();
        const file = await (await root.getFileHandle(fileName)).getFile();
        const settings = JSON.parse(await file.text());
        return object(settings) ? settings : {};
    } catch (error) {
        if (error.name !== "NotFoundError") console.warn("Could not read global display preferences", error);
        return {};
    }
}

export async function writeGlobalDisplay(edits) {
    const root = await navigator.storage.getDirectory();
    const file = await root.getFileHandle(fileName, { create: true });
    const stream = await file.createWritable();
    await stream.write(JSON.stringify(combineDisplayEdits(await readGlobalDisplay(), undefined, edits)));
    await stream.close();
}

function node(tag, text) {
    const element = document.createElement(tag);
    if (text) element.textContent = text;
    return element;
}

export function showDisplayForm(dialog, context, save) {
    const edits = {};
    let confirming = false;
    let saving = false;
    let error = "";
    function draw() {
        const { global, settings, identity, capability, running } = context;
        const pendingGlobal = identity ? global : combineDisplayEdits(global, undefined, edits);
        const pendingSettings = identity ? combineDisplayEdits(settings, identity, edits) : settings;
        const { request, effective, reasons, override } = resolveDisplay(pendingGlobal, pendingSettings, identity, capability);
        const gpu = effective.renderer === "gpu";
        const restart = running && controls.some(([key, , , reason]) => reason && Object.hasOwn(edits, key));
        dialog.replaceChildren(node("h2", "Display"), node("p", identity ? "Preferences for this disc" : "Global display preferences"));
        const filters = node("fieldset");
        filters.append(node("legend", "Filters"));
        const crt = effective.display_crt !== "off";
        for (const [key, name, choices, restartReason] of controls) {
            if (key === "display_crt") dialog.append(filters);
            if (key === "crt_strength" && !crt) continue;
            if (crt && (key === "display_filter" || key === "sharpness")) continue;
            if (key === "widescreen_hud" && effective.display_widescreen !== "auto") continue;
            if (key === "sharpness" && effective.display_filter !== "spatial") continue;
            const row = node("div");
            row.className = "display-setting";
            const label = node("label", name + " ");
            const select = node(key === "sharpness" ? "input" : "select");
            if (key === "sharpness") {
                select.type = "number";
                select.min = "0";
                select.max = "1";
                select.step = "any";
                select.value = request[key];
                select.required = true;
            }
            select.name = key;
            select.disabled = key.startsWith("texture_") || saving || confirming;
            for (const [value, name] of key === "sharpness" ? [] : choices) {
                const reason = displayUnavailable(key, value, effective, gpu, capability);
                const item = node("option", reason && !select.disabled ? name + " · " + reason : name);
                item.value = JSON.stringify(value);
                item.disabled = !!reason;
                item.selected = key === "texture_pack" && value !== "off" ? request[key] !== "off" : value === request[key];
                select.append(item);
            }
            select.onchange = () => {
                if (key === "sharpness" && !select.reportValidity()) return;
                const value = key === "sharpness" ? select.valueAsNumber : JSON.parse(select.value);
                const original = identity ? sanitize(discValues(settings, identity)) : sanitize(global);
                if (original[key] === value) delete edits[key];
                else edits[key] = value;
                draw();
                dialog.querySelector(`[name="${key}"]`)?.focus();
            };
            label.append(select);
            row.append(label);
            const effectiveLabel = choices.find(([value]) => value === effective[key])?.[1];
            if (request[key] !== effective[key]) row.append(node("small", ` Effective: ${effectiveLabel}. ${reasons[key] ?? ""}`));
            if (key.startsWith("texture_")) row.append(node("small", " " + desktopOnly));
            if (key === "anisotropy" && gpu) row.append(node("small", " The browser may apply a lower level."));
            if (key === "vsync") row.append(node("small", " " + compositor));
            if (key === "pacing") row.append(node("small", " Keeps the machine thread busy between fields so heavy scenes run on fast cores. Uses a full CPU core."));
            if (identity && !Object.hasOwn(override, key)) row.append(node("small", " Inherited"));
            if (identity && Object.hasOwn(override, key) && !select.disabled) {
                const inherit = node("button", "Use global setting");
                inherit.onclick = () => { edits[key] = undefined; draw(); };
                row.append(inherit);
            }
            if (Object.hasOwn(edits, key)) {
                row.append(node("small", restart && restartReason ? ` Pending. Restart required. ${restartReason}` : " Pending"));
            }
            if (key === "display_crt") {
                const note = {
                    off: "Picture smoothing applies when the CRT filter is off.",
                    tv: "Softer colour edges and a little glow around bright details.",
                    monitor: "Fine vertical stripes and sharp text.",
                    arcade: "A coarser dot pattern and richer colours.",
                    scanlines: "Horizontal lines only. They fade in smaller windows.",
                };
                row.append(node("small", " " + note[effective.display_crt]));
            }
            const group = ["display_crt", "crt_strength", "display_filter", "sharpness"].includes(key) ? filters : dialog;
            group.append(row);
        }
        const conflict = ["vsync", "frame_pacing"].some(key => Object.hasOwn(edits, key))
            && request.vsync === "on" && request.frame_pacing === "immediate";
        if (error || conflict) dialog.append(node("p", error || "Choose a frame pacing policy other than Immediate."));
        if (confirming) dialog.append(node("p", "The title will restart from boot. Unsaved progress will be lost. Restarting while the game is saving can damage that save."));
        const cancel = node("button", confirming ? "Keep playing" : "Cancel");
        cancel.disabled = saving;
        cancel.onclick = () => {
            if (confirming) { confirming = false; draw(); }
            else dialog.close();
        };
        const apply = node("button", confirming ? "Restart from boot" : restart ? "Apply and restart" : "Apply");
        apply.disabled = saving || conflict || !Object.keys(edits).length;
        apply.onclick = async () => {
            if (dialog.querySelector('input[name="sharpness"]')?.reportValidity() === false) return;
            if (restart && !confirming) { confirming = true; draw(); return; }
            saving = true;
            draw();
            try {
                await save({ edits: { ...edits }, effective, restart });
                dialog.close();
            } catch (failure) {
                error = failure.message;
                saving = confirming = false;
                draw();
            }
        };
        dialog.oncancel = event => { if (saving) event.preventDefault(); };
        dialog.append(cancel, apply);
    }
    draw();
    dialog.showModal();
}
