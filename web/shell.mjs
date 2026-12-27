// The Rune shell over a title page (docs/rune-gui-rust.md, slice 6): Rune's transparent canvas
// stacked over the game's canvas draws the HOME screen (over the dimmed, paused game, without
// blur) and the stats overlay. The game's frames, workers and WebGPU canvas are untouched.
// The boundary is small: the page calls the bundle's `game_*` exports, and the bundle calls
// `globalThis.alchemiiShell` with JSON (pause, resume, reset, menu, slots, overlay
// preferences).

export const overlayKey = "alchemii-overlay";

export function overlayPreferences() {
    try {
        const value = JSON.parse(localStorage.getItem(overlayKey) ?? "null");
        return value && typeof value === "object" && !Array.isArray(value) ? value : {};
    } catch {
        return {};
    }
}

/** The bundle's folder: the site's `shell/`, or undefined when the site has none. */
async function bundle(site) {
    if (!site || new URLSearchParams(location.search).get("shell") === "0") return undefined;
    if (!navigator.gpu) return undefined;
    const base = new URL("../../shell/", import.meta.url);
    try {
        const response = await fetch(new URL("app.js", base), { method: "HEAD", cache: "no-store" });
        return response.ok ? base : undefined;
    } catch {
        return undefined;
    }
}

/**
 * Mounts the shell over `display` (the element holding the game canvases) when the site has
 * the bundle. `commands` handles pause, resume, reset, menu, save and load. Resolves to the
 * page's handle, or undefined for the game-only page. `lost(open)` is called when the shell can
 * draw no longer: the page then goes on without it, as it does on a site that has none.
 */
export async function mountShell({ site, display, screen, calibrating, commands, lost, calls = {} }) {
    const base = await bundle(site);
    if (!base) return undefined;
    let open = false, gone = false, remove = () => {};
    globalThis.alchemiiShell = {
        ...calls,
        overlay: () => overlayPreferences(),
        saveOverlay(value) {
            try { localStorage.setItem(overlayKey, JSON.stringify(value)); } catch { /* kept for this page only */ }
        },
        command({ name, slot }) {
            if (name === "pause") open = true;
            if (name === "resume") open = false;
            const handler = commands[name];
            if (!handler) throw new Error("Not available in the browser yet.");
            handler(slot);
        },
        lost() {
            if (gone) return;
            gone = true;
            remove();
            lost?.(open);
        },
    };
    // Rune makes an inline canvas as wide as its parent, so the canvas fills a box: the whole
    // window where the game has it (over the menu, or full screen), else the game's picture.
    // Calibration marks points of the picture, so its box is always exactly the picture.
    const box = document.createElement("div");
    box.id = "rune-shell-box";
    box.style.cssText = "position:absolute;left:0;top:0;width:0;height:0;z-index:1;pointer-events:none";
    const canvas = document.createElement("canvas");
    canvas.id = "rune-shell";
    canvas.setAttribute("aria-label", "HOME menu");
    canvas.style.cssText = "display:block;width:100%;height:100%;outline:none;background:transparent";
    box.append(canvas);
    display.append(box);
    const place = () => {
        const whole = "embed" in document.documentElement.dataset || document.fullscreenElement === display;
        const picture = whole && !calibrating()
            ? { offsetLeft: 0, offsetTop: 0, offsetWidth: display.clientWidth, offsetHeight: display.clientHeight }
            : screen();
        box.style.left = picture.offsetLeft + "px";
        box.style.top = picture.offsetTop + "px";
        box.style.width = picture.offsetWidth + "px";
        box.style.height = picture.offsetHeight + "px";
    };
    const observer = new ResizeObserver(place);
    for (const element of display.querySelectorAll(":scope > canvas")) observer.observe(element);
    observer.observe(display);
    document.addEventListener("fullscreenchange", place);
    place();
    remove = () => {
        observer.disconnect();
        document.removeEventListener("fullscreenchange", place);
        box.remove();
    };
    const shell = await import(new URL("app.js", base).href);
    await shell.default({ module_or_path: new URL("app_bg.wasm", base) });
    shell.start_game(canvas.id);
    if (gone) return undefined;
    return {
        canvas,
        place,
        isOpen: () => open,
        toggle: () => shell.game_home(),
        navigate: step => shell.game_navigate(step),
        pads: samples => shell.game_pads(JSON.stringify(samples)),
        stats: figures => shell.game_stats(JSON.stringify(figures)),
        key: name => shell.game_key_name(name),
        status: line => shell.game_status(line),
        // The page's state changed (calibration, learning, phones, storage): the shell's pages
        // read it again, once the bundle has the export.
        refresh: () => shell.game_refresh?.(),
        shortcut: () => String(overlayPreferences().shortcut ?? "f3"),
    };
}
