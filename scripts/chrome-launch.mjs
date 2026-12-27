import { existsSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";

// Logical file bytes (including the on-disk index), after the browser exits.
export function wasmCacheBytes(profile) {
    const root = join(profile, "Default", "Code Cache", "wasm");
    if (!existsSync(root)) return 0;
    let bytes = 0;
    for (const entry of readdirSync(root, { recursive: true, withFileTypes: true })) {
        if (entry.isFile()) bytes += statSync(join(entry.parentPath, entry.name)).size;
    }
    return bytes;
}

// A second Chrome process must start the game with empty save slots. Visit a
// static resource first so no player worker holds a synchronous OPFS handle.
// This profile is private to one single-title run of chrome_compare.py.
export async function resetRouteSaves(url, send, until, evaluate) {
    const resource = new URL("machine-worker.mjs", url).href;
    await send("Page.navigate", { url: resource });
    await until(() => evaluate(`location.href === ${JSON.stringify(resource)} && document.readyState === "complete"`),
        "save reset page");
    await evaluate(`(async () => {
        const { scope } = await (await fetch("./build.json")).json();
        await (${clearSaveSlots})(navigator.storage, scope);
    })()`);
}

export async function clearSaveSlots(storage, scope) {
    if (!scope) throw new Error("Missing game storage scope");
    const root = await storage.getDirectory();
    const dir = await root.getDirectoryHandle(scope);
    // Check both slots before removing either. A missing save can indicate
    // that the origin changed or that the first launch lacked persistent OPFS.
    await dir.getFileHandle("storage-a");
    await dir.getFileHandle("storage-b");
    await dir.removeEntry("storage-a");
    await dir.removeEntry("storage-b");
}

// Opens a title's page with the disc that the site's server offers, which only a page that
// starts by itself asks for. Its start is held back until the driver has made the settings and
// sets `alchemiiDriverStart`.
export async function holdServedStart(url, send) {
    url.searchParams.set("play", "");
    await send("Page.enable");
    await send("Page.addScriptToEvaluateOnNewDocument", { source: `
        addEventListener("click", event => {
            if (event.target.id === "start" && !window.alchemiiDriverStart) event.stopImmediatePropagation();
        }, true);
    ` });
}
