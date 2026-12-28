// Games added in this browser (docs/rune-gui-rust.md, slice 6). The Rune home's Add a game
// tile and a drop on the home page keep the file in the origin private file system, or in
// IndexedDB where the browser has no OPFS, under the site title it matches. A title page
// finds its disc here when the server serves none. The list itself lives in localStorage.

const directory = "rewiind-games";
const listKey = "rewiind-added";
const database = "rewiind-games";
const decoder = new TextDecoder();

function stored(key) {
    try { return localStorage.getItem(key); } catch { return null; }
}
function store(key, value) {
    try { localStorage.setItem(key, value); } catch { /* optional metadata */ }
}

/** The games added in this browser: `{ id, key?, name, code, file, size, added }`. */
export function addedGames() {
    try {
        const list = JSON.parse(stored(listKey) ?? "[]");
        return Array.isArray(list) ? list.filter(entry => typeof entry?.id === "string") : [];
    } catch {
        return [];
    }
}

function saveList(list) {
    store(listKey, JSON.stringify(list));
}

/** Records `entry` in place of the one with its id. */
export function keepEntry(entry) {
    saveList([...addedGames().filter(other => other.id !== entry.id), entry]);
}

async function opfs() {
    if (!navigator.storage?.getDirectory) return undefined;
    try {
        const root = await navigator.storage.getDirectory();
        return await root.getDirectoryHandle(directory, { create: true });
    } catch {
        return undefined;
    }
}

function idb(mode, run) {
    return new Promise((resolve, reject) => {
        const open = indexedDB.open(database, 1);
        open.onupgradeneeded = () => open.result.createObjectStore("files");
        open.onerror = () => reject(open.error);
        open.onsuccess = () => {
            const db = open.result;
            try {
                const request = run(db.transaction("files", mode).objectStore("files"));
                request.onsuccess = () => resolve(request.result);
                request.onerror = () => reject(request.error);
            } catch (error) {
                reject(error);
            } finally {
                db.close();
            }
        };
    });
}

async function keep(id, file) {
    const dir = await opfs();
    if (dir) {
        const handle = await dir.getFileHandle(id, { create: true });
        const writable = await handle.createWritable();
        try {
            await file.stream().pipeTo(writable);
        } catch (error) {
            await dir.removeEntry(id).catch(() => {});
            throw error;
        }
        return "opfs";
    }
    // IndexedDB keeps its own copy of the File's bytes.
    await idb("readwrite", files => files.put(file, id));
    return "indexeddb";
}

/** The stored file of an added game, or undefined. */
export async function gameFile(id) {
    const dir = await opfs();
    if (dir) {
        try {
            return await (await dir.getFileHandle(id)).getFile();
        } catch { /* not in OPFS: an older IndexedDB copy, perhaps */ }
    }
    try {
        return await idb("readonly", files => files.get(id)) ?? undefined;
    } catch {
        return undefined;
    }
}

/** The stored disc of site title `key`, or undefined. */
export async function titleDisc(key) {
    const entry = addedGames().find(entry => entry.key === key);
    return entry && gameFile(entry.id);
}

/** Reads a plain disc image's header: game code, disc number, revision and internal name. */
export async function discHeader(file) {
    const bytes = new Uint8Array(await file.slice(0, 0x80).arrayBuffer());
    if (bytes.length < 0x80) return undefined;
    const view = new DataView(bytes.buffer);
    const wii = view.getUint32(0x18) === 0x5D1C9EA3;
    const gamecube = view.getUint32(0x1C) === 0xC2339F3D;
    if (!wii && !gamecube) return undefined;
    const code = decoder.decode(bytes.subarray(0, 6));
    if (!/^[A-Z0-9]{6}$/.test(code)) return undefined;
    const name = decoder.decode(bytes.subarray(0x20, 0x80)).replace(/\0[\s\S]*$/, "").replace(/[^\x20-\x7e]/g, "").trim();
    return { code, discNumber: bytes[6], revision: bytes[7], name, console: wii ? "Wii" : "GameCube" };
}

/** The site title a header belongs to (same code, disc number and revision). */
export async function matchTitle(titles, header, base) {
    const candidates = titles.filter(title => title.code === header.code);
    for (const title of candidates) {
        try {
            const build = await (await fetch(new URL(`./titles/${title.key}/build.json`, base))).json();
            if ((build.discNumber ?? 0) === header.discNumber && (build.revision ?? 0) === header.revision) return title;
        } catch { /* an unreadable build matches nothing */ }
    }
    return candidates.length === 1 ? candidates[0] : undefined;
}

/**
 * Adds `file`: stores it and records it in the list. Returns the entry; `entry.key` names the
 * site title it plays, and an entry without one is shown with the reason.
 */
export async function addGame(file, titles, base) {
    const header = await discHeader(file);
    const title = header && await matchTitle(titles, header, base);
    const id = title ? `title-${title.key}` : `file-${Date.now().toString(36)}`;
    const entry = {
        id, key: title?.key, code: header?.code ?? "", name: header?.name || file.name,
        file: file.name, size: file.size, added: Date.now(),
    };
    if (title) {
        entry.where = await keep(id, file);
        if (header.name && !stored("rewiind-disc-name:" + title.key)) store("rewiind-disc-name:" + title.key, header.name);
    }
    keepEntry(entry);
    return entry;
}

/** Forgets an added game and its stored file. */
export async function removeGame(id) {
    saveList(addedGames().filter(entry => entry.id !== id));
    const dir = await opfs();
    await dir?.removeEntry(id).catch(() => {});
    await idb("readwrite", files => files.delete(id)).catch(() => {});
}
