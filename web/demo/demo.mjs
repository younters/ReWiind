// The home page of a site that builds games in the browser (docs/web-demo.md): what it does in place of a server.
import { addedGames, gameFile, keepEntry, removeGame } from "./library.mjs";

const folderName = "rewiind-games";
let version;

function missing() {
    if (!globalThis.isSecureContext || !globalThis.crossOriginIsolated) return "ReWiind needs a secure page with shared memory. Reload the page, or try a current desktop browser.";
    if (!navigator.serviceWorker) return "ReWiind needs service workers, which this browser or private window has off.";
    if (!navigator.storage?.getDirectory) return "ReWiind keeps games in the browser's own storage, which this browser or private window doesn't have.";
    if (!navigator.gpu) return "ReWiind draws with WebGPU, which this browser doesn't have. Try a current Chrome or Edge on a computer.";
}

/** Gets the site ready. Fails with what the browser lacks. */
export async function start() {
    const problem = missing();
    if (problem) throw new Error(problem);
    await navigator.serviceWorker.register("./service-worker.js", { updateViaCache: "none" });
    await navigator.serviceWorker.ready;
    if (!navigator.serviceWorker.controller) {
        await new Promise(resolve => navigator.serviceWorker.addEventListener("controllerchange", resolve, { once: true }));
    }
    version = await fetch("./compiler/build.json").then(async own => own.ok ? (await own.json()).version : undefined).catch(() => undefined);
}

const titleOf = ({ key, code, title, platform }) => ({ key, code, title, platform });

/** The games in this browser, as `site.json` lists a site's. */
export const titles = () => addedGames().filter(own => own.key && own.version).map(titleOf);

function build(file, keepDisc, tell) {
    return new Promise((resolve, reject) => {
        const worker = new Worker("./compiler/build-worker.mjs", { type: "module" });
        const finish = (settle, value) => { worker.terminate(); settle(value); };
        worker.onmessage = ({ data }) => {
            if (data.error !== undefined) finish(reject, new Error(data.error));
            else if (data.game) finish(resolve, data);
            else tell(data);
        };
        worker.onerror = event => finish(reject, new Error(event.message || "The compiler stopped. The browser may be out of memory."));
        worker.postMessage({ file, keepDisc });
    });
}

/** Builds the game in `file` and keeps both here. Gives its title. */
export async function add(file, tell) {
    // Ask while the drop or the click still counts as the user's.
    navigator.storage.persist?.().catch(() => {});
    const { game, version } = await build(file, true, tell);
    const entry = {
        id: `title-${game.key}`, key: game.key, code: game.code, title: game.title, platform: game.platform, version,
        name: game.banner?.name || game.code, file: file.name, size: file.size, added: Date.now(), where: "opfs",
    };
    keepEntry(entry);
    if (game.banner) {
        try { localStorage.setItem(`rewiind-banner:${game.key}`, JSON.stringify(game.banner)); } catch { /* the game shows its code */ }
    }
    return titleOf(entry);
}

/** Builds a game again if the site's compiler is another one now. */
export async function refresh(key, tell) {
    const entry = addedGames().find(own => own.key === key);
    if (!entry || !version || entry.version === version) return;
    const file = await gameFile(entry.id);
    if (!file) throw new Error("The browser no longer has this game's disc. Add it again.");
    keepEntry({ ...entry, version: (await build(file, false, tell)).version });
}

/** Removes a game with its disc. Its saves stay. */
export async function remove(key) {
    await removeGame(`title-${key}`);
    const folder = await (await navigator.storage.getDirectory()).getDirectoryHandle(folderName, { create: true });
    for (const ending of ["wasm", "json"]) await folder.removeEntry(`build-${key}.${ending}`).catch(() => {});
}
